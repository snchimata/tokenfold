#!/usr/bin/env bash
# Install the paired binaries from one explicitly selected Tokenfold release.
set -euo pipefail
umask 077
export LC_ALL=C
unset TAR_OPTIONS

fail() { printf 'Tokenfold install: %s\n' "$1" >&2; exit 1; }
tag=${1:-}
tag_pattern='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[A-Za-z0-9]+([.-][A-Za-z0-9]+)*)?$'
[[ $# -le 2 && ${#tag} -le 80 && $tag =~ $tag_pattern ]] || fail 'specify an explicit version tag (for example v0.7.0)'
root=${2:-${HOME:?}/.local/share/tokenfold/install}
while [[ $root == */ && $root != / ]]; do root=${root%/}; done
[[ $root == /* && $root != / ]] || fail 'install root must be an absolute non-root path'
case "$root/" in */./*|*/../*) fail 'install root must not contain dot segments' ;; esac
case "$(uname -s):$(uname -m)" in
    Linux:x86_64) target=x86_64-unknown-linux-musl ;;
    Linux:aarch64|Linux:arm64) target=aarch64-unknown-linux-musl ;;
    Darwin:x86_64) target=x86_64-apple-darwin ;;
    Darwin:arm64) target=aarch64-apple-darwin ;;
    *) fail 'unsupported platform (use the matching release archive)' ;;
esac

repo=snchimata/tokenfold
asset=tokenfold-$target.tar.gz
base=https://github.com/$repo/releases/download/$tag
# Before 8.4, curl cannot enforce --max-filesize on a response without Content-Length.
curl -q --version | awk 'NR == 1 { split($2,v,"."); ok=($1=="curl" && v[1] ~ /^[0-9]+$/ && v[2] ~ /^[0-9]+$/ && (v[1]>8 || (v[1]==8 && v[2]>=4))) } END { exit !ok }' || fail 'curl 8.4 or newer is required'
scratch=$(mktemp -d "${TMPDIR:-/tmp}/tokenfold-install.XXXXXXXX")
stage=
lock=
cleanup() {
    if [[ -n $stage ]]; then rm -rf -- "$stage" || :; fi
    if [[ -n $lock ]]; then rmdir -- "$lock" || :; fi
    rm -rf -- "$scratch" || :
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
download() {
    curl -q --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --max-redirs 4 --max-time 120 --max-filesize "$2" --output "$scratch/$1" "$base/$1" || fail 'release download failed'
    [[ $(wc -c < "$scratch/$1") -le $2 ]] || fail 'release download exceeds its size limit'
}
download SHA256SUMS 65536
expected=$(awk -v name="$asset" '
    { sub(/\r$/, "") }
    $2 == name || $2 == "*" name {
        n++; hash=$1
        exact=($0 == hash "  " name || $0 == hash " *" name)
    }
    END { if (n == 1 && exact && length(hash) == 64 && hash ~ /^[0-9a-fA-F]+$/) print tolower(hash); else exit 1 }
' "$scratch/SHA256SUMS") || fail 'missing, invalid or duplicate archive checksum'
download "$asset" 134217728
bundle=$scratch/$asset
if command -v sha256sum >/dev/null; then
    actual=$(sha256sum < "$bundle")
else
    actual=$(shasum -a 256 < "$bundle")
fi
[[ ${actual%% *} == "$expected" ]] || fail 'archive SHA-256 verification failed'
if command -v gh >/dev/null; then
    GH_PROMPT_DISABLED=1 gh attestation verify "$bundle" --hostname github.com --repo "$repo" \
        --signer-workflow "$repo/.github/workflows/release.yml" --source-ref "refs/tags/$tag" \
        --deny-self-hosted-runners >/dev/null || fail 'archive attestation verification failed'
else
    printf '%s\n' 'GitHub CLI not found; verified SHA-256 only, not release provenance.' >&2
fi

archive=$scratch/archive.tar
# Cap the expanded archive before asking tar to enumerate or extract it.
gzip -dc -- "$bundle" | head -c 134234113 > "$archive" || fail 'invalid or oversized release archive'
[[ $(wc -c < "$archive") -le 134234112 ]] || fail 'oversized release archive'
members=$(tar -tf "$archive") || fail 'invalid release archive'
[[ $members == $'tokenfold\ntokenfold-proxy' || $members == $'tokenfold-proxy\ntokenfold' ]] || fail 'unexpected release archive members'
# GNU and BSD tar differ only in owner columns here. No links, special files, or oversized output.
tar --numeric-owner -tvf "$archive" | awk '
    { size=($2 ~ /^[0-9]+\/[0-9]+$/ ? $3 : $5); if ($1 !~ /^-/ || size !~ /^[0-9]+$/ || size < 1 || size > 67108864) exit 1 }
    END { if (NR != 2) exit 1 }
' || fail 'invalid release archive entries'
for binary in tokenfold tokenfold-proxy; do
    tar -xOf "$archive" -- "$binary" > "$scratch/$binary" || fail 'could not unpack release archive'
    [[ -s $scratch/$binary ]] || fail 'empty executable in release archive'
done

[[ ! -L $root ]] || fail 'install root must not be a link'
mkdir -p -- "$root"
root=$(cd -P -- "$root" && pwd -P)
[[ $root != / && $root != // ]] || fail 'install root must not resolve to the filesystem root'
destination=$root/$tag
lock_path=$root/.tokenfold-lock-$tag
mkdir -- "$lock_path" 2>/dev/null || fail 'could not acquire the version install lock; retry when the other installer exits'
lock=$lock_path
matches_install() (
    [[ -d $destination && ! -L $destination ]] || exit 1
    shopt -s nullglob dotglob
    entries=("$destination"/*)
    [[ ${#entries[@]} == 2 ]] || exit 1
    for binary in tokenfold tokenfold-proxy; do
        file=$destination/$binary
        [[ -f $file && ! -L $file && -x $file ]] && cmp -s "$file" "$scratch/$binary" || exit 1
    done
)
if [[ -e $destination || -L $destination ]]; then
    matches_install || fail 'destination already contains different or unmanaged files'
else
    stage=$(mktemp -d "$root/.tokenfold-install.XXXXXXXX")
    mkdir -- "$stage/$tag"
    for binary in tokenfold tokenfold-proxy; do
        install -m 0755 "$scratch/$binary" "$stage/$tag/$binary"
    done
    # The version lock serializes installers; the parent operand avoids nesting under a target.
    mv -n -- "$stage/$tag" "$root/" || fail 'could not publish the installation'
    matches_install || fail 'destination already contains different or unmanaged files'
fi
printf 'Tokenfold binaries: %s\n' "$destination"
