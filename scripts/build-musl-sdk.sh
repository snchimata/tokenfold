#!/bin/sh
# Run from the repository root inside the Rust Alpine builder.
set -eu
target=$1
out=$2
case "$(uname -m):$target" in
    x86_64:x86_64-unknown-linux-musl|aarch64:aarch64-unknown-linux-musl) ;;
    *) echo "wrong host for musl SDK target: $target" >&2; exit 1 ;;
esac
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-/tmp/tokenfold-musl-target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C target-feature=-crt-static"
# The builder's musl Python is used at compile time; the wheel keeps the cp311 ABI.
python3 -m venv /tmp/tokenfold-maturin
/tmp/tokenfold-maturin/bin/pip install --disable-pip-version-check 'maturin==1.16.0'
mkdir -p "$out"
/tmp/tokenfold-maturin/bin/maturin build --release --locked --target "$target" \
    --compatibility musllinux_1_2 --interpreter /usr/bin/python3 \
    --out "$out" -m crates/tokenfold-py/Cargo.toml
if [ "${3:-}" != "wheel-only" ]; then
    cargo build --locked --release --target "$target" -p tokenfold-node
    cp "$CARGO_TARGET_DIR/$target/release/libtokenfold_node.so" "$out/tokenfold.node"
fi
