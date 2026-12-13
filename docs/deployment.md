# Deploy Tokenfold on a team host

Run the proxy next to the clients that use it. Each host keeps its own
settings, ledger, and recovery data. No license key or analytics upload is
required. Forwarding sends requests to the configured upstream; a local
proxy is not an offline provider.

## Native service

Install a verified CLI/proxy pair for your [platform](platform-support.md).
On Linux, you can use the [systemd user service](service.md) for the local
loopback proxy. For a managed team service, run it in the foreground under
your normal service manager and a dedicated account. Set a private, absolute
`TOKENFOLD_DATA_DIR` and keep configuration outside the project checkout.
Start with the [proxy configuration reference](configuration.md#proxy-startup-settings):

```toml
[proxy]
bind = "127.0.0.1:8787"
upstream = "https://provider.example"
no_env_proxy = true
```

Replace the example with an upstream you trust to receive the request data.
Keep credentials in your service manager's private secret mechanism, not
versioned configuration, flags, or health URLs. Keep loopback unless you have
a separately secured network boundary: a proxy token does not encrypt HTTP.

Ordinary forwarding trusts loopback peers even when a token is configured.
On a multi-user host, isolate the service and clients or use a
[private Unix socket](configuration.md#unix-socket-proxy). If a gateway
connects over loopback, authenticate callers there and expose only the
forwarding routes they need, not the local control endpoints.

```sh
tokenfold-proxy --config /etc/tokenfold/tokenfold.toml
# Check from the same host with the service's bind/config settings.
tokenfold-proxy --config /etc/tokenfold/tokenfold.toml --healthcheck
```

Use `--stateless` only when persistent state is not wanted, and do not
combine it with settings requiring a persistent recovery store. See the
[security model](security-model.md) before sharing access or retaining data.

## Container candidate

The [Compose example](../examples/docker-compose.yml) requires a verified
`TOKENFOLD_IMAGE`, a trusted `TOKENFOLD_PROXY_UPSTREAM`, and a private
`TOKENFOLD_PROXY_TOKEN` in the service environment. It publishes the port on
host loopback and uses a read-only root filesystem with a persistent `/data`
volume. Treat container operator access as privileged; do not share resolved
environment output. The manual container rehearsal does not publish an image
or prove that a 0.7 registry image or attestation exists.

Follow the [container guide](container.md) for launch and health checks.
Clients reaching the proxy from a non-loopback peer must send the proxy
secret as `X-TokenFold-Proxy-Token`; reserve `Authorization` for the provider.
Publishing a port on host loopback does not guarantee the container sees
a loopback peer.

## Daily operation

Check readiness before routing clients. Keep [metrics](observability.md) local.
For offline reporting, [export gain snapshots](gain.md#roll-up-savings-across-local-ledgers)
from independent ledgers with the same scope and duration. Protect the
snapshots as request metadata. For two project exports covering 30 days, run
this in a private directory on the rollup host:

```sh
tokenfold gain --merge host-a.json host-b.json --scope project --since 30d --json
```

The report omits individual rows and cannot be merged again. These are
local counts, not provider billing. Before an upgrade, back up state
required by your recovery policy. `tokenfold retrieve gc`
respects leases; a confirmed ledger reset clears savings history, not recovery
data.
