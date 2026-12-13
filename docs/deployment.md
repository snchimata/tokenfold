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

For non-loopback access, require an authenticated TLS gateway and isolate
the proxy so clients cannot bypass the gateway. A shared proxy token checks
access, not individual identities or tenant permissions. If you set
`--allow-unauthenticated-bind` without a proxy token, forwarding and retrieval
have **no built-in client authentication**. Keep `/v1/retrieve`,
`/v1/retrieve/{hash}` and `/v1/retrieve/stats` private: a hash is not a credential.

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

## Multiple replicas and session affinity

Tokenfold has no Redis backend or shared replay service. Deterministic
transforms can run on any replica with the same input, policy, tokenizer
and version. That does **not** make recovery data interchangeable. Give
each replica its own private data directory and ledger. Never point
concurrent writers at the same session files.

At an authenticated gateway, pin each tenant's conversation to one
replica using a stable, opaque session identifier. Route follow-ups,
retrieval and expansion to that same replica. Don't derive affinity from
prompt text or put credentials in routing keys. Keep the replica and its
store available for the agreed recovery window. If the store is missing,
stop using references and replay the original content from the client;
don't silently drop referenced data. Spend limits, metrics and response
cache entries are local, not fleet-wide.

## Claude Code cloud routes

Use native Claude Code **2.1.337** in a trusted project. These experimental
targets start their own stateless loopback proxy, not a shared service.
Configure cloud authentication for the native client. Set identifiers in
the launcher environment, not in project settings. Remove conflicting
backend selectors and base URL overrides before previewing.

```sh
# Microsoft Foundry: bare resource name, not a URL
ANTHROPIC_FOUNDRY_RESOURCE=example-resource tokenfold launch claude-foundry --dry-run
# Vertex AI: project ID or number and a single matching region
ANTHROPIC_VERTEX_PROJECT_ID=example-project CLOUD_ML_REGION=us-east5 tokenfold launch claude-vertex --dry-run
```

- [Foundry](https://code.claude.com/docs/en/microsoft-foundry): the child
  uses a local `/anthropic` base. Requests go to the named resource under
  `services.ai.azure.com` with one API key or bearer credential.
- [Vertex](https://code.claude.com/docs/en/google-vertex-ai): the child
  uses a local `/v1` base with a bearer credential. The project, location
  and Anthropic publisher path must match the selected regional or global
  Google endpoint. Do not use a per-model region override.
- [Bedrock](#bedrock-through-a-signing-gateway): use your translating and
  signing gateway. Tokenfold does not sign AWS requests.

Remove `--dry-run` only when ready to contact the provider. Use `--model`
for a deployed model and put native arguments after `--`. The launcher
disables user, project and local Claude setting sources to prevent endpoint
overrides. Managed policies still apply. The proxy rejects conflicting
credentials, off-route requests and bodies outside its inspection limit.
It does not sandbox the native client or its tools. Numeric loopback HTTP
upstreams are for isolated fixtures with explicit **synthetic** credentials
only, never cloud credentials. Local routing checks do not verify IAM,
deployment availability or live provider responses.

## Bedrock through a signing gateway

If your client already uses the AWS SDK, prefer [preparing Converse kwargs
before signing](sdk-migration.md#prepare-a-bedrock-converse-request-before-signing).
For an unsigned HTTP client, use a gateway **you operate**. This is not a
native Bedrock endpoint or an AWS credential manager.

1. On a private host, configure the gateway to accept only authenticated
   requests for a fixed region, allowed models and operations. For this
   example accept only `POST /model/<approved-model-id>/converse`.
   Configure the gateway's AWS SDK with its own least-privilege role.
2. Start Tokenfold on that host with the gateway as its only upstream.
   Use an isolated client and a trusted configuration without route overrides.
   Replace the example HTTPS origin with the gateway's actual address.

   ```sh
   tokenfold-proxy --bind 127.0.0.1:8787 --no-env-proxy --stateless \
     --upstream https://signer.example.invalid --no-compress
   ```

3. Send the unsigned [Converse request](https://docs.aws.amazon.com/bedrock/latest/APIReference/API_runtime_Converse.html)
   to the same path on the loopback proxy. Use a gateway-specific credential,
   not an AWS key or a Tokenfold proxy token, for gateway authentication.
   This passthrough does not compress or redact the body. Do not send AWS
   credentials or already signed requests through this path.
4. Have the gateway validate the request and construct a **new** SDK call
   from allowlisted fields. Never forward the incoming authorization, host
   or signing headers to AWS. The gateway signs the final outbound request
   using its own credentials and returns the service response. A change to
   the host, path or body can invalidate a [SigV4 signature](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html).

First check the gateway boundary with a local mock and synthetic data. A
successful proxy response does not prove that AWS signing works. A Messages
client such as Claude Code needs a compatible translating gateway, not a
Converse path substitution. The ordinary Claude launcher refuses native
cloud-backend mode; do not combine it with a Bedrock backend selector.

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
