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

## Daily operation

Check readiness before routing clients. Keep [metrics](observability.md) local.
For offline team reporting, [merge gain snapshots](gain.md) with equal windows
from independent ledgers; these counts are not provider billing. Before an
upgrade, back up state required by your recovery policy. `tokenfold retrieve gc`
respects leases; a confirmed ledger reset clears savings history, not recovery
data.
