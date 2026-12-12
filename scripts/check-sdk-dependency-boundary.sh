#!/usr/bin/env bash
set -euo pipefail

check() {
    cargo tree --locked --color never --target all --edges normal,build --prefix none --format '{p}' "$@" |
        awk -v artifact="$2" '$1 ~ /^(attohttpc|curl|curl-sys|http-client|hyper|hyper-util|isahc|reqwest|surf|ureq|wasi-http|wreq)$/ {
            print "Unexpected HTTP client dependency in " artifact ": " $0; found = 1
        } END { exit found }'
}

# Resolve each published native library independently. The proxy and its client
# are not part of either installed SDK's in-process runtime dependency graph.
check -p tokenfold-py --features extension-module
check -p tokenfold-node
# CLI discovery uses a bounded numeric-loopback health exchange, not a general client.
check -p tokenfold-cli
