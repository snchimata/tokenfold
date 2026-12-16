#!/usr/bin/env bash
set -euo pipefail

context=$1
arch=$2
version=$3
expected_machine=$4
for binary in tokenfold tokenfold-proxy; do
    readelf -h "$context/$binary" | grep -F "$expected_machine" >/dev/null
    program_headers=$(readelf -l "$context/$binary")
    if grep -q INTERP <<< "$program_headers"; then
        echo "$binary is not a static executable" >&2
        exit 1
    fi
    dynamic_section=$(readelf -d "$context/$binary")
    if grep -Fq '(NEEDED)' <<< "$dynamic_section"; then
        echo "$binary has dynamic library dependencies" >&2
        exit 1
    fi
done

name="tokenfold-image-ci-${GITHUB_RUN_ID}-${GITHUB_RUN_ATTEMPT}-${arch}"
image="$name:local"
volume="$name-data"
cleanup() {
    timeout 10s docker rm -f "$name-tls" >/dev/null 2>&1 || true
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker volume rm "$volume" >/dev/null 2>&1 || true
    docker image rm "$image" >/dev/null 2>&1 || true
}
trap cleanup EXIT
# The containerd store counts compressed blobs as well as unpacked snapshots.
store=$(docker info --format '{{json .DriverStatus}}')
output=()
if [[ $store == *io.containerd.snapshotter.v1* ]]; then
    output=(--output type=image,compression=zstd,compression-level=15,force-compression=true)
fi
if [[ -n ${TOKENFOLD_BUILD_METADATA:-} ]]; then
    output+=(--metadata-file "$TOKENFOLD_BUILD_METADATA")
fi
docker build --platform "linux/$arch" -f Dockerfile -t "$image" "${output[@]}" "$context"
test "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image")" = "linux/$arch"
test "$(docker image inspect --format '{{.Config.User}}' "$image")" = '65532:65532'
for binary in tokenfold tokenfold-proxy; do
    actual=$(docker run --rm --entrypoint "/usr/local/bin/$binary" "$image" --version)
    case "$actual" in *" $version") ;; *) echo "Unexpected $binary version: $actual" >&2; exit 1;; esac
done
# Containerd can report only compressed blobs until the first run unpacks the image.
size=$(docker image inspect --format '{{.Size}}' "$image")
echo "Docker image size after first run: $size bytes"
test "$size" -lt 25000000

token='image-smoke-token-not-a-secret'
docker volume create "$volume" >/dev/null
docker run -d --name "$name" --read-only --mount "type=volume,source=$volume,destination=/data" \
    -e "TOKENFOLD_PROXY_TOKEN=$token" -e TOKENFOLD_PROXY_UPSTREAM=https://example.invalid \
    -p 127.0.0.1::8787 "$image" >/dev/null
port=$(docker inspect --format '{{(index (index .NetworkSettings.Ports "8787/tcp") 0).HostPort}}' "$name")
base="http://127.0.0.1:$port"
ready=false
for _ in {1..60}; do
    if docker exec "$name" /usr/local/bin/tokenfold-proxy --healthcheck --bind 0.0.0.0:8787; then
        ready=true
        break
    fi
    sleep 1
done
if [[ $ready != true ]]; then docker logs "$name"; exit 1; fi
mountpoint=$(docker volume inspect --format '{{.Mountpoint}}' "$volume")
test "$(sudo stat -c '%u:%g' "$mountpoint")" = '65532:65532'
status() { curl --silent --show-error --max-time 3 -o /dev/null -w '%{http_code}' "$@" "$base/health"; }
check_auth() {
    test "$(status)" = 401
    test "$(status -H 'X-TokenFold-Proxy-Token: wrong-token')" = 401
    test "$(status -H "X-TokenFold-Proxy-Token: $token")" = 200
    test "$(status -H "X-TokenFold-Proxy-Token: $token" -H 'Host: unapproved.example')" = 421
}
check_auth
docker stop "$name" >/dev/null
# Bind the tested image to the staged executables, not just their version strings.
image_id=$(docker inspect --format '{{.Image}}' "$name")
test "$image_id" = "$(docker image inspect --format '{{.Id}}' "$image")"
for binary in tokenfold tokenfold-proxy; do
    docker cp "$name:/usr/local/bin/$binary" - | tar -xO | cmp "$context/$binary" -
done
echo "Verified image ID: $image_id"
if [[ -n ${TOKENFOLD_BUILD_METADATA:-} ]]; then
    python3 - "$TOKENFOLD_BUILD_METADATA" "$image_id" <<'PY'
import hashlib, json, re, sys
with open(sys.argv[1], "rb") as stream:
    build = json.load(stream)
digest = build["containerimage.digest"]
predicate = build["buildx.build.provenance"]
# Containerd can identify the tested image by its OCI index instead of a config.
if "containerimage.config.digest" in build:
    identity = build["containerimage.config.digest"]
else:
    descriptor = build.get("containerimage.descriptor", {})
    if descriptor.get("mediaType") != "application/vnd.oci.image.index.v1+json" or descriptor.get("digest") != digest:
        sys.exit("Missing matching Buildx OCI index")
    identity = digest
if identity != sys.argv[2] or not all(re.fullmatch("sha256:[a-f0-9]{64}", d) for d in (identity, digest)):
    sys.exit("Buildx digest does not identify the tested image")
if predicate.get("buildDefinition", predicate).get("buildType") != "https://mobyproject.org/buildkit@v1":
    sys.exit("Missing Buildx provenance")
# Never dump build arguments or local paths to the job log.
encoded = json.dumps(predicate, sort_keys=True, separators=(",", ":")).encode()
print("Buildx result:", digest, "provenance SHA256:", hashlib.sha256(encoded).hexdigest())
PY
fi
(cd "$context" && sha256sum tokenfold tokenfold-proxy)
if docker run --rm --network none --entrypoint /usr/local/bin/tokenfold-proxy "$image" \
    --healthcheck --bind 0.0.0.0:8787; then
    echo 'healthcheck unexpectedly succeeded without a running proxy' >&2
    exit 1
fi
python3 scripts/smoke_container_https.py "$image" "$name-tls"
python3 scripts/smoke_compose.py "$image"
# Fixed service names belong only on a disposable hosted runner.
if [[ ${RUNNER_ENVIRONMENT:-} == github-hosted ]]; then
    export TOKENFOLD_PROXY_TOKEN="$token" TOKENFOLD_PROXY_UPSTREAM=https://example.invalid
    TOKENFOLD_IMAGE=$image_id
    export TOKENFOLD_IMAGE
    service() { "$context/tokenfold" service "$1" --runtime "$runtime" "${@:2}"; }
    state() { service status --json | python3 -c 'import sys,json; print(json.load(sys.stdin)["state"])'; }
    base=http://127.0.0.1:8787
    for runtime in docker podman; do
        if [[ $runtime == podman ]]; then
            docker save "$image" | podman --remote=false load
            id=${TOKENFOLD_IMAGE#sha256:}
            test "$(podman --remote=false image inspect --format '{{.Id}}' "$id")" = "$id"
        fi
        test "$(state)" = not-installed
        service install
        case "$(state)" in created|configured) ;; *) exit 1 ;; esac
        service ensure --installed-only
        test "$(state)" = running
        service restart
        for _ in {1..30}; do
            if [[ $(status) == 401 ]]; then break; fi
            sleep 1
        done
        check_auth
        service stop
        case "$(state)" in stopped|exited) ;; *) exit 1 ;; esac
        service uninstall
        test "$(state)" = not-installed
        "$runtime" volume inspect tokenfold-data >/dev/null
    done
fi

echo 'Image smoke passed; no live-provider TLS or OCI provenance was tested.'
