#!/bin/sh
set -eux

ARCH="$(uname -m)"
VERSION="${VERSION:-$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)}"

# Prerelease AppImages use their own tag; download newer candidates explicitly.
update_tag=latest
case "${VERSION%%+*}" in
    *-*) update_tag="v$VERSION" ;;
esac

export ARCH VERSION
export UPINFO="gh-releases-zsync|${GITHUB_REPOSITORY%/*}|${GITHUB_REPOSITORY#*/}|$update_tag|*$ARCH.AppImage.zsync"
export OUTPATH="$PWD/dist"
export OUTNAME=tokenfold-"$VERSION"-anylinux-"$ARCH".AppImage
export ICON="DUMMY"
export DESKTOP="DUMMY"
export MAIN_BIN="/usr/bin/tokenfold"

pacman -Syu --noconfirm --needed rustup git binutils
rustup toolchain install 1.98 --profile minimal

cargo build --release --locked -p tokenfold-cli -p tokenfold-proxy
install -Dm755 target/release/tokenfold /usr/bin/tokenfold
install -Dm755 target/release/tokenfold-proxy /usr/bin/tokenfold-proxy

quick-sharun "$MAIN_BIN" /usr/bin/tokenfold-proxy
quick-sharun --make-appimage
quick-sharun --simple-test ./dist/*.AppImage

APPIMAGE=$(echo ./dist/*.AppImage)

update_section=$(LC_ALL=C readelf --string-dump=.upd_info "$APPIMAGE")
test "$(printf '%s\n' "$update_section" | sed -n 's/^ *\[ *0\]  //p')" = "$UPINFO"

version_out=$("$APPIMAGE" --version)
printf '%s\n' "$version_out" | grep -qxF "tokenfold $VERSION"
proxy_version=$("$APPIMAGE" tokenfold-proxy --version)
printf '%s\n' "$proxy_version" | grep -qxF "tokenfold-proxy $VERSION"

# stdin/payload smoke test
compressed=$(printf '{"messages":[{"role":"user","content":"hello"}]}' \
  | "$APPIMAGE" compress --format json)
printf '%s\n' "$compressed" | grep -q '"content":"hello"'

# compression test: the documented 120-row uniform fixture must fold and save tokens
receipt=$(mktemp)
folded=$("$APPIMAGE" compress examples/toon_metrics.json --format json --representation folded \
  --receipt-file "$receipt")
jq '{status, original_tokens, compressed_tokens, saved_tokens, estimator}' "$receipt"
jq -e '.status == "compressed" and .saved_tokens > 0 and .estimator.is_exact == true' "$receipt" >/dev/null
printf '%s\n' "$folded" | jq -e '.__tf_rows__ | length == 120' >/dev/null
rm -f "$receipt"
