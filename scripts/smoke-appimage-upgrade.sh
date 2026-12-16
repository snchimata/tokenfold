#!/usr/bin/env bash
# Side-by-side upgrade and rollback, not a test of remote update discovery.
set -euo pipefail
version=$1
prior_sha=$2
arch=$(uname -m)
old="tokenfold-0.6.2-anylinux-$arch.AppImage"
new="tokenfold-$version-anylinux-$arch.AppImage"
test "$old" != "$new"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
install -m 500 "$old" "appimage/$new" "$work/"
cp examples/toon_metrics.json "$work/source.json"
read -r digest filename < "appimage/$new.sha256"
test "$filename" = "$new"
cd "$work"
printf '%s  %s\n' "$prior_sha" "$old" "$digest" "$new" > checks
sha256sum --strict -c checks
export APPIMAGE_EXTRACT_AND_RUN=1 HOME="$work" TMPDIR="$work"
export TOKENFOLD_ANALYTICS_ENABLED=false TOKENFOLD_DATA_DIR="$work/data" TOKENFOLD_CONFIG_DIR="$work/config"
test "$("./$old" --version)" = "tokenfold 0.6.2"
"./$old" compress source.json --format json --receipt-file receipt.json > prior.folded
test "$("./$new" --version)" = "tokenfold $version"
test "$("./$new" tokenfold-proxy --version)" = "tokenfold-proxy $version"
"./$new" decode prior.folded > upgraded.json
"./$old" decode prior.folded > rollback.json
"./$new" compress source.json --format json --representation folded --receipt-file candidate.json > candidate.folded
"./$old" decode candidate.folded > reverse.json
python3 -I - <<'PY'
import json
from pathlib import Path

def ordered(name):
    return json.loads(Path(name).read_bytes(), object_pairs_hook=tuple)

for name in ("prior.folded", "candidate.folded"):
    if len(json.loads(Path(name).read_bytes())["__tf_rows__"]) != 120:
        raise SystemExit(f"expected 120 folded rows in {name}")
if not ordered("source.json") == ordered("upgraded.json") == ordered("rollback.json") == ordered("reverse.json"):
    raise SystemExit("AppImage upgrade or rollback changed ordered JSON")
PY
sha256sum --strict -c checks
echo "AppImage $arch: verified 0.6.2 folded data through $version and rollback"
