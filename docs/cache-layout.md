# Prompt layout for agents that wake repeatedly

When an agent resumes for a new task, keep the part of the request that has
already been sent unchanged and put the new work at the end. This gives the
provider an opportunity to reuse its prompt cache. It does not guarantee a cache
hit, faster requests, or lower billing.

## Keep the prefix stable

- Keep system and developer instructions, stable reference material, and the
  tool catalog in the same order and format. Avoid regenerating tool descriptions
  or sorting the catalog on each wake.
- Reuse earlier messages and tool results as sent. Append the latest task,
  timestamps, status notes, and new tool exchanges rather than inserting them
  into the prior history or system instructions.
- If you intentionally change instructions, tools, or replayed history, treat
  the changed portion as new. Keep independent conversations separate; do not
  reuse a session ID to join them.

For example, an inventory agent could keep the inventory rules and the tool
definitions fixed. On the first wake it appends “Check aisle A”; on the next it
replays that task and its completed tool exchange unchanged, then appends
“Check aisle B” and the current stock timestamp. Moving that timestamp into the
system instructions would change the early part of the request on every wake.

## What Tokenfold does today

- The proxy defaults to `--cache-mode stable` on supported Chat Completions,
  Anthropic Messages, and Responses routes. It rewrites eligible units, not the
  entire request envelope. A recognized lossless session pins its first accepted
  compression policy. `--cache-mode token` uses the current policy without those
  stable forwarding commitments. See
  [provider observation routes](configuration.md#provider-observation-routes).
- Stable forwarding can recognize a continuing conversation when the provider
  history and routing scope make it unambiguous. A changing
  `previous_response_id` alone does not identify a session. Proxy commitments
  are in memory by default; a configured
  [observation ledger](configuration.md#restart-safe-observation-commitments) can
  retain them across restarts. That ledger is not the provider's prompt cache.
- If you call the local `/v1/compress` endpoint before sending a provider
  request, replay the returned provider bytes in later compression calls with
  the same [local session ID](configuration.md#local-compression-sessions). Use
  [`frozen_prefix_messages`](configuration.md#freeze-the-provider-prefix) if you
  know exactly how many leading provider entries should be excluded from
  optional rewriting. This setting is not automatic cache detection, and
  mandatory masking still applies.
- The proxy does not move or insert Anthropic `cache_control` markers. Its
  [layout checker](configuration.md#anthropic-cache-layout-diagnostics) can warn
  on stderr about a definite invalid layout or a calendar date in the system
  prompt. These warnings do not change the selected request or policy and do
  not replace normal request accounting. The detector does not interpret
  billing headers. No warning does not mean the provider accepted or reused
  the layout.

## Check actual cache use

On repeat requests, look at `provider_usage.cache_read_tokens` and
`provider_usage.cache_write_tokens` in the proxy's terminal measurement events when
those counters are available. Compare like requests on the same provider,
model, and route. A missing counter is unknown, not zero; local token savings
are not provider cache reads. See the
[proxy measurement notes](../README.md#drop-in-proxy-for-openai-compatible-clients).

For explicit provider previews, `tokenfold inspect`, simulation and proxy
events can report `stable_prefix_sha256`. It hashes the original request
from byte zero through the end of the Anthropic system value, last leading
Chat system message, Responses instructions or Gemini system instruction
(where supported). Earlier fields and whitespace count. Treat this digest
as correlatable metadata, not a cache hit or a compression policy digest.

`prefix_alignment` is the fraction of those bytes shared consecutively
from byte zero with the projected or forwarded prefix (1 means the entire
original prefix matched). Diagnostics are optional: both bodies must fit
64 KiB, and ambiguous input, detected secrets or expired inspection time
can suppress them.

For an explicitly declared provider request, `tokenfold inspect --format
anthropic --fidelity lossless --receipt-format json` (or `--format openai`)
reports a calendar date in the system prefix as a potential cache risk.
The `cache` assessment compares the raw bytes up to the end of Anthropic's
top-level `system` value, Chat's last leading `system` message, or Responses'
top-level `instructions` value. It compares against the bytes actually returned
by the preview, not a hypothetical transform. The advisory does not expose
the date, steer the preview's selected bytes, or write a session commitment.
It does not imply provider cache reuse. The bounded scan abstains
on ambiguous wire, after redaction or deadline, or if either body exceeds 64 KiB.
