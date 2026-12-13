#!/usr/bin/env bash
# One CycloneDX SBOM for each released CLI/proxy binary per target, excluding
# Cargo build-only dependencies. Keep TARGETS in sync with the
# cross-compile matrix in .github/workflows/release.yml (checked by
# scripts/ci-workflow.test.mjs).
set -euo pipefail

TARGETS=(
  x86_64-apple-darwin
  aarch64-apple-darwin
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-musl
  x86_64-pc-windows-msvc
)

for target in "${TARGETS[@]}"; do
  cargo cyclonedx --describe binaries --no-build-deps --format json --target "$target" --target-in-filename
done

python3 scripts/bundle-release-sboms.py target/release-sboms/tokenfold-sboms.tar.gz "${TARGETS[@]}"
python3 scripts/release_sboms.py target/release-sboms/tokenfold-sboms.tar.gz
