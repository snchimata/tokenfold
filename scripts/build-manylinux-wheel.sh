#!/usr/bin/env bash
set -euo pipefail

image=ghcr.io/pyo3/maturin:v1.16.0@sha256:50bf2ff99eeff7b09332bad9baf4a5e925e2502304ae2f88f48ce8c06fd9957c
mkdir -p dist
docker run --rm --volume "$GITHUB_WORKSPACE:/io" --env CARGO_TARGET_DIR=/tmp/cargo-target \
  "$image" build --release --locked --target "$WHEEL_TARGET" --compatibility manylinux2014 \
  --interpreter /opt/python/cp312-cp312/bin/python --out dist -m crates/tokenfold-py/Cargo.toml

# Newer runner libc can mask a nonportable native import. Test the same wheel at the floor.
docker run --rm --pull never --network none --cap-drop ALL --security-opt no-new-privileges \
  --user 1000:1000 --volume "$GITHUB_WORKSPACE/dist:/wheel:ro" --entrypoint /bin/bash "$image" -ec '
    test "$(getconf GNU_LIBC_VERSION)" = "glibc 2.17"
    for version in 311 313; do
      python=/opt/python/cp$version-cp$version/bin/python
      "$python" -I -m pip install --no-index --no-deps --no-cache-dir --target "/tmp/sdk$version" /wheel/*.whl
      cd "/tmp/sdk$version"
      "$python" -ES -c "import tokenfold; assert tokenfold.prepare(\"offline\").output == \"offline\""
    done
  '
