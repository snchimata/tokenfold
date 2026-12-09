#!/bin/sh
# Smoke only installed, exact-version tarballs, with no network or CLI fallback.
set -eu
tarballs=$1
version=$2
arch=$(node -p 'process.arch')
cd "$(mktemp -d)"
set -- "$tarballs/tokenfold-$version.tgz" "$tarballs/tokenfold-native-linux-$arch-musl-$version.tgz"
if [ -f "$tarballs/tokenfold-cli-linux-$arch-$version.tgz" ]; then
    set -- "$@" "$tarballs/tokenfold-cli-linux-$arch-$version.tgz"
fi
npm install --offline --ignore-scripts --omit=optional --no-audit --no-fund "$@"
TOKENFOLD_BINARY_PATH=/not-a-tokenfold-cli node --input-type=module <<'JS'
import assert from 'node:assert/strict';
import { prepare, restore } from 'tokenfold';
import { count } from 'tokenfold/lowlevel';

assert.equal(process.platform, 'linux');
assert.equal(process.report.getReport().header.glibcVersionRuntime, undefined);
const value = { answer: 42 };
const d = await prepare(value, { targetTokens: 32, requireTarget: true });
assert.equal(d.budget_status, 'met');
assert.deepEqual(JSON.parse(await restore(d.output)), value);
assert.equal((await count(d.output)).tokens, d.tokens_after);
await assert.rejects(import('tokenfold/cli'), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });
JS
if [ "$#" -eq 3 ]; then
    test "$(node_modules/.bin/tokenfold --version)" = "tokenfold $version"
    test "$(node_modules/.bin/tokenfold-proxy --version)" = "tokenfold-proxy $version"
fi
