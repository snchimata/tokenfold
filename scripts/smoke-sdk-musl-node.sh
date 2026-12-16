#!/bin/sh
# Smoke only installed, exact-version tarballs, with no network or CLI fallback.
set -eu
read_only=0
if [ "$1" = --installed ]; then
    read_only=1
else
    tarballs=$1
    version=$2
    arch=$(node -p 'process.arch')
    cd "$(mktemp -d)"
    set -- "$tarballs/tokenfold-$version.tgz" "$tarballs/tokenfold-native-linux-$arch-musl-$version.tgz"
    if [ -f "$tarballs/tokenfold-cli-linux-$arch-$version.tgz" ]; then
        set -- "$@" "$tarballs/tokenfold-cli-linux-$arch-$version.tgz"
    fi
    npm install --offline --ignore-scripts --omit=optional --no-audit --no-fund "$@"
fi
TOKENFOLD_SMOKE_READ_ONLY="$read_only" TOKENFOLD_BINARY_PATH=/not-a-tokenfold-cli node --input-type=module <<'JS'
import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { Tokenfold, prepare, prepareRequest, restore } from 'tokenfold';
import { count } from 'tokenfold/lowlevel';

assert.equal(process.platform, 'linux');
assert.equal(process.report.getReport().header.glibcVersionRuntime, undefined);
if (process.env.TOKENFOLD_SMOKE_READ_ONLY === '1') {
    for (const directory of ['/tmp', process.cwd()]) {
        assert.throws(() => writeFileSync(`${directory}/tokenfold-smoke-write-probe`, '', { flag: 'wx' }),
            { code: 'EROFS' });
    }
}
const value = { answer: 42 };
const d = await prepare(value, { targetTokens: 32, requireTarget: true });
assert.equal(d.budget_status, 'met');
assert.deepEqual(JSON.parse(await restore(d.output)), value);
assert.equal((await count(d.output)).tokens, d.tokens_after);
const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const body = { model: 'gpt-4o', messages: [
    { role: 'assistant', tool_calls: [{ id: 'fixture', type: 'function',
        function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'fixture', content: original },
] };
const prepared = await prepareRequest(body, { protocol: 'openai_chat' });
assert.equal(prepared.changed, true);
assert.equal(prepared.output.messages[1].content, '{"rows":[1,2,3,4,5]}');
assert.equal(prepared.output.messages[0], body.messages[0]);
assert.equal(body.messages[1].content, original);
const require = createRequire(import.meta.url);
assert.ok(require.cache[require.resolve(`@tokenfold/native-linux-${process.arch}-musl`)]);
const client = new Tokenfold();
assert.equal((await client.prepare(value)).output, d.output);
client.close();
await assert.rejects(client.prepare('closed'), { name: 'UnavailableError', code: 'closed' });
await assert.rejects(import('tokenfold/cli'), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });
JS
if [ "$#" -eq 3 ]; then
    test "$(node_modules/.bin/tokenfold --version)" = "tokenfold $version"
    test "$(node_modules/.bin/tokenfold-proxy --version)" = "tokenfold-proxy $version"
fi
