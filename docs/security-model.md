# Security and data handling

Tokenfold is local-first, not a sandbox or a credential store. The operating
system account that runs it and the application that supplies configuration
are trusted. Treat request bodies, tool output, and project files as data;
they must not be able to authorize a new upstream, namespace, or filesystem
root. A user who can modify the executable, trusted configuration, or local
state is outside this boundary.

## Trust by surface

| Surface | Trust and persistence |
| --- | --- |
| CLI compression and native SDKs | Compression runs in-process. Receipts can contain identifiers and diagnostic metadata. A host enables the filesystem retrieval store explicitly for SDK calls; SharedContext values use that store and the client namespace. A handoff key is not an authorization credential. |
| Proxy | Trusted startup configuration selects the provider and any upstream proxy. The proxy can keep a local run-file, store, and configured analytics ledger. Private attempt logs and per-request receipt files are opt-in. Do not enable those options if the corresponding state must stay in memory. |
| MCP | Stdio is the transport. Host configuration controls retrieval scope and optional workspace access; project-local configuration cannot authorize reads. Only enable workspace reads for a directory you intend to expose to the client. |
| Optional Select runtime and integrations | Provision and trust the runtime, model artifacts and adapters separately. The host application's providers and third-party frameworks have their own networking, tracing, and storage policies. |

Use a private directory for state and keep it out of shared workspaces,
commits, and backup destinations that should not receive its contents. An
expiry can end access before the bytes are physically reclaimed. In
particular, a SharedContext expiry does not guarantee immediate erasure;
delete an entry explicitly when required. See
[configuration and retention](configuration.md#bounded-authorized-retrieval)
and [SharedContext](sdk-migration.md).

## Proxy boundary

- Prefer the default loopback bind or a private Unix socket. For TCP clients
  outside loopback, keep authentication enabled and use an authenticated
  gateway plus network isolation. The proxy's listener does not turn the
  connection into HTTPS; provide inbound TLS at the gateway if required.
- The proxy credential is sent as `X-TokenFold-Proxy-Token`. Provider
  `Authorization` remains a separate credential and goes upstream. Do not
  put a proxy token into the provider header.
- Limit allowed Host names to the names clients actually use. Browser-origin
  checks and body ceilings are additional controls, not substitutes for
  authentication. A request to a forwarding route may contain data that is
  forwarded unchanged in a bypass or another uninspected path. In contrast,
  bypass on local `/v1/compress` still masks recognized secrets.
- Recognized-secret redaction is not a proof that content is safe to disclose.
  Opaque bytes, unusual encodings, custom credentials and private non-secret
  data may fall outside redaction. Review what can leave the provider boundary,
  and never send synthetic receipts as evidence that real data was safe.

### Explicit gateway, not TLS interception

Tokenfold does not install a root certificate, intercept another site's
TLS, or provide remote control through a man-in-the-middle proxy. Configure
clients to use a dedicated endpoint that you own. If a client cannot select
one, leave its connection direct. Do not disable certificate verification.

For example, an operator using Caddy can configure an explicit HTTPS site
with [client certificate verification](https://caddyserver.com/docs/caddyfile/directives/tls).
Use a dedicated client CA for authorized callers. Allow only the exact
forwarding method and path needed, such as `POST /v1/messages`, and reject
other requests before [reverse proxying](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy)
to the private loopback listener. Set the upstream Host to the loopback
address and port. Never expose control routes or relay caller-selected
Tokenfold routing headers. The proxy sees the gateway as a trusted local
peer: enforce authentication and authorization at the gateway itself.
Verify an untrusted certificate, an unexpected path and an unauthenticated
request all fail before permitting real traffic. This is an operator
integration, not a bundled or qualified gateway.

## Offline and air-gapped use

Pre-stage verified packages, runtime dependencies, and any explicitly approved
model artifacts. Native compression and SDK handoff do not need a provider
connection. Proxy forwarding, downloads, package managers and explicit live
evaluation can require egress; loopback health/discovery is separate from
provider traffic. For an enforced air gap, deny egress in the host, container,
or network policy. `TOKENFOLD_OFFLINE=1` refuses optional Select dependency
provisioning; it does not disable intentionally configured proxy routes or an
application's provider client. `python -B -m tokenfold_select_runtime verify APPROVAL`
checks local approval pins without running the worker.

There is no extra telemetry endpoint. Forwarding uses the selected upstream
and its configured network path (including DNS and applicable environment
gateways; use `--no-env-proxy` for direct connections). External agents,
installer downloads, package managers, update tools and live evaluation are
not governed by the Select provisioning switch. The Linux binary job traces
IP connection and send attempts in a loopback-only namespace: local
simulation, startup and health must not contact another IP endpoint, and
forwarding may contact only the configured fixture, even on a redirect.
This covers the exercised paths, not arbitrary external code or every OS.

CI checks the standalone
CLI and the Python and Node native libraries for known general HTTP client
dependencies. The CLI still uses a fixed numeric-loopback health check for
proxy discovery; the dependency check is not a network policy. A stateless
proxy disables the analytics ledger and
TCP run-file registration and defaults retrieval to memory; explicitly
configured stores, logs and receipts are separate.

### Optional local analytics export

There is no automatic upload. `tokenfold telemetry show` tells you whether
the trusted host's **local** analytics is enabled without reading the ledger.
To create a file for manual review:

```sh
tokenfold telemetry export --anonymous --output review.json
```

This reads only the configured local ledger (if enabled), ignores worktree
configuration, creates a new file without overwriting one, and never sends it.
Use trusted local paths and an export filename distinct from the ledger or
its coordination files. The export contains coarse bands for the number of
counted ledger records and estimated net token savings, not billing totals or
distinct people or requests. It omits per-record rows, paths, models, provider
labels, timestamps, exact counts and projected savings. Fewer than 20 counted
records, disabled analytics, or a missing ledger yields `activity: null`. A
malformed or oversized ledger (over 16 MiB) is refused rather than sampled.
Coarse aggregates are not a formal anonymity guarantee; review what you share.

See also [platform support](platform-support.md) and
[troubleshooting](troubleshooting.md).
