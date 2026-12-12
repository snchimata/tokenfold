#!/usr/bin/env bash
set -euo pipefail

tmp="$(mktemp -d)"
trap 'rm -f -- "$tmp/actionlint" "$tmp/actionlint.tar.gz"; rmdir -- "$tmp"' EXIT
archive="$tmp/actionlint.tar.gz"
curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 -o "$archive" \
  https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz
checksum=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
printf '%s  %s\n' "$checksum" "$archive" | sha256sum -c -
tar -xzf "$archive" -C "$tmp" actionlint
# This gate checks GitHub Actions syntax and expressions, not optional embedded-script linters.
"$tmp/actionlint" -shellcheck= -pyflakes=
