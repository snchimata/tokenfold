# Container image

The container image is built from already-verified, static musl release binaries.
The runtime is `scratch`, uses UID and GID 65532, and stores local state in
`/data`. The proxy has bundled public TLS roots; mount a separately trusted CA
bundle if your upstream or outbound proxy needs one. No container image has
been published or qualified by the presence of this recipe alone.

For a local build, make a **private** staging directory containing only the two
verified binaries for the same Linux architecture and an empty data directory:

```sh
mkdir -p "$stage/data"
cp /path/to/verified/tokenfold /path/to/verified/tokenfold-proxy "$stage/"
touch "$stage/data/.keep"
docker build --platform linux/amd64 -f Dockerfile -t tokenfold:local "$stage"
```

On Docker's containerd image store, the rehearsal adds
`--output type=image,compression=zstd,compression-level=15,force-compression=true`
before `"$stage"`. This store can count compressed layers alongside unpacked
files. Run both binaries before checking that Docker reports fewer than
25,000,000 bytes; the initial size may omit unpacked files.

Use `linux/arm64` instead for the arm64 binaries. Do not use an unverified
archive or mix architectures. The image recipe does
not download or validate the executables. After building, check its architecture,
both version strings, size, TLS behavior and health on the target runtime.
Release image provenance and both supported architectures require separate
qualification; use an immutable image digest when available.

The manual release rehearsal includes local-only image smoke jobs on native
amd64 and arm64 runners. They use the same run's verified paired archives, not
another Cargo build, and do not push an image. Each job checks the Buildx
config digest (or OCI index digest on containerd when the config digest is
absent) against the tested image ID and records a hash of the build provenance.
This local check is not a signed registry attestation.

A separate native Linux host-network run binds the proxy and a mock HTTPS
upstream to ephemeral `127.0.0.1` ports. It rejects
the mock's private CA before forwarding an HTTP request, then mounts only the
public CA certificate and verifies one successful request. This exercises
outbound HTTPS against a loopback mock, not live-provider TLS or the provenance
of a published OCI image.

The same job runs `python3 scripts/smoke_compose.py tokenfold:local` with its
local image name and Docker Compose. To reproduce it, use a disposable local
Docker engine with port 8787 free. The test refuses to pull or build, checks
that the example requires a token, verifies the loopback binding and health
authorization, then recreates the service and reads back a synthetic CLI
output from its data volume. It removes its own test project and volume.
This checks Docker Compose, not Podman compatibility or a registry download.

On disposable GitHub-hosted runners the same rehearsal also exercises
the CLI service lifecycle with Docker and native Linux Podman. It loads
the local Docker archive into Podman and checks the image ID before reuse.
Both engines must pass host authentication after restart and retain their
data volume after uninstall. This does not exercise Podman Compose.

## Manage a local container service

Use a trusted local Docker engine (default context) or native Linux Podman.
Use a trusted PATH and a **verified local image ID**, not a tag. The CLI
doesn't pull images or verify provenance. Set `TOKENFOLD_PROXY_TOKEN` privately
before running these commands. The engine stores the token in container
configuration, so anyone with engine access can read it.

```sh
export TOKENFOLD_IMAGE=sha256:...  # replace with the full 64-hex image ID
export TOKENFOLD_PROXY_UPSTREAM=https://api.openai.com
tokenfold service install --runtime docker
tokenfold service ensure --runtime docker --installed-only
tokenfold service status --runtime docker --json
tokenfold service restart --runtime docker
tokenfold service stop --runtime docker
tokenfold service start --runtime docker
tokenfold service uninstall --runtime docker
```

Use `--runtime podman` instead for Podman. Repeat the runtime on every
command; omitting it selects the native service, not the last runtime.
Don't pass `--proxy`, `--config` or a Claude profile. Use an HTTPS upstream
origin, with no credentials, query or fragment.

`install` creates a stopped `tokenfold-proxy` container with a read-only
root filesystem, a writable `tokenfold-data` volume and a host port fixed
to `127.0.0.1:8787`. `ensure` installs if needed and starts the container.
Keep the same environment for install and ensure. Uninstall before changing
the image, upstream or token. Uninstall retains the data volume; don't
share it with other deployments. Install, ensure, start and restart check
the existing volume's ownership label, local driver and driver options.
A failed volume check does not prevent stopping the container.
The engine handles failure restarts, not
login startup.

Status reports engine state, **not** readiness. Before routing traffic,
check that host requests to `/health` without a token and with an invalid
token return 401, then that the correct `X-TokenFold-Proxy-Token` returns
200. Stop the service if these checks fail. See the network caveats below.

## Compose and network checks

To run the local image with Compose or Podman Compose:

```sh
export TOKENFOLD_IMAGE=tokenfold:local
export TOKENFOLD_PROXY_TOKEN='replace-with-a-long-random-secret'
export TOKENFOLD_PROXY_UPSTREAM='https://api.openai.com'
docker compose -f examples/docker-compose.yml up -d
```

Choose the HTTPS provider origin you intend to use. The token must contain
1â€“1024 visible ASCII characters without spaces; generate a long random token.
The example publishes `127.0.0.1:8787` on the host and uses a named volume
for `/data`. The container must bind `0.0.0.0:8787` for port forwarding, so
the proxy requires `TOKENFOLD_PROXY_TOKEN` on non-loopback requests. Clients
send it as `X-TokenFold-Proxy-Token`, not as the provider's `Authorization`
header. Other containers on the same network can reach the proxy; treat the
network and token as sensitive. Some runtimes or forwarding setups may make
connections appear loopback to the proxy, bypassing its remote-peer token check;
verify the effective peer and authorization behavior before exposing the port.
Environment variables are visible to container
administrators. Protect the data volume and avoid publishing the port to an
untrusted network. Existing volumes must be writable by UID 65532.

The Host guard accepts loopback names by default. A client using the Compose
service name as its HTTP Host must explicitly allow that name. If needed, add
this `command` to the service (preserving both bind flags):

```yaml
command: ["--bind", "0.0.0.0:8787", "--allow-non-loopback-bind", "--allowed-host", "tokenfold"]
```

Allow only the actual trusted hostname. This does not relax the token check.

The image healthcheck probes the local proxy at port 8787 and needs no token.
If you override the bind or port, also override the healthcheck to match. To
view the CLI version, override the image entrypoint with
`--entrypoint /usr/local/bin/tokenfold` and pass `--version`.
