# Troubleshooting

Start with the exact versions of the CLI, proxy, and native SDK you installed.
If a report or log is needed, review it for local paths, identifiers, and
sensitive content before sharing it.

| Symptom | Likely cause and action |
| --- | --- |
| CLI cannot find a verified local proxy | Run `tokenfold --json doctor` to check the discovered run records and config. For a [local health check](configuration.md#local-proxy-health-check), run `tokenfold-proxy --healthcheck --bind 127.0.0.1:8787` with the actual numeric loopback address and assigned port (for example, `[::1]:8787` for IPv6). Wildcard binds probe the matching loopback address. Hostnames, remote addresses and port zero fail. The probe does not start a proxy or contact a provider. Stateless and Unix-socket proxies are not returned by TCP discovery. |
| The proxy returns 401, 403, or 421 | Check the proxy token header, control-route Origin or Fetch Metadata, and the Host allowlist. Do not fix token errors by moving a proxy token to provider `Authorization` or disabling authentication. |
| A request receives 413 or compression is skipped on a large body | The body ceiling and the compression admission threshold are separate. Check the actual body size, report reason and trusted [size settings](configuration.md#compression-size-thresholds); do not enlarge both limits blindly. |
| HTTP 429 with `local proxy rate limit exceeded` | The request or token window is full. Honor `Retry-After` and check [local rate limits](configuration.md#local-proxy-rate-limits) before changing provider quotas. |
| HTTP 429 with `local spend budget unavailable or exceeded` | Check `spend_budget.status` on loopback `/stats`. For `unavailable`, check for an active stream. For `unpriced` or `exhausted`, review terminal usage and wait for the next window. Even with `available`, verify the route, model pricing and estimated input cost against the [budget rules](configuration.md#process-local-spend-budget). |
| Two answers have the same ID and usage | Check for `X-TokenFold-Response-Cache: hit`. That response reused a previous answer; do not count its usage twice. Disable the [exact response cache](configuration.md#exact-response-cache) if you need independent samples. |
| A separate client reports a provider TLS or routing error | Verify the trusted upstream URI, CA bundle, and ambient HTTP proxy settings. A passing local health check does not test provider connectivity or TLS trust. |
| A retrieval or handoff key cannot be found | Check the configured namespace, store, age and retention. A marker or key is not permission to retrieve an original from another namespace. Return to the original source if the entry is expired or gone. |
| Node cannot load its native addon or pip cannot find a wheel | Check runtime floor, architecture, OS, GNU versus musl on Linux, and matching package versions in the [platform matrix](platform-support.md). The native Node API does not silently fall back to the CLI. |
| A Unix socket path is refused | Use an absolute path in a private run directory. [Socket rules](configuration.md#unix-socket-proxy) explain ownership, stale sockets, and safe cleanup. |

See the [security model](security-model.md) before exposing a proxy or sharing
retained originals.

## Keep a stored original available for a handoff

A local store operator can retain an original for a named holder without
reading its payload. Use the original's 64-character SHA-256 hash and the
same filesystem store and namespace that produced it:

```sh
tokenfold retrieve lease HASH --holder job-42 --retain-secs 3600
tokenfold retrieve release HASH --holder job-42
```

Use `--retrieval-store PATH` or `--retrieval-namespace NAME` after the hash
to override the resolved store or namespace. The commands respect configured
namespace authorization and refuse auto-discovered project retrieval settings;
pass `--config` for a trusted operator configuration. Use a non-secret holder
label. Repeating `lease` for the same holder can extend but cannot shorten its
lease; `release` only gives up that holder's lease and is safe to repeat.

While any lease is active, `retrieve gc` continues to protect the stored bytes
even after their original TTL. A lease cannot recover already collected bytes.
Releasing the last lease does not delete the original; its normal TTL and GC
rules resume. Leases are local metadata, not extra namespace permissions. With
`--json`, the status is `leased`, `released`, or `not_held`; `leased` also gives
the Unix expiration time in seconds.
