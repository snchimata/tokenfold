import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import * as tf from '../dist/index.js';
import { native } from '../dist/native.js';

const fixtureRoot = new URL('../../../tests/fixtures/sdk-prepare/', import.meta.url);

function withoutUnitTiming(reply) {
  for (const unit of reply.receipt.units ?? []) {
    assert.ok(Number.isSafeInteger(unit.elapsed_micros));
    delete unit.elapsed_micros;
  }
  return reply;
}

test('private prepare matches the shared wire fixtures and optional installed Python', async () => {
  const fixtures = ['lossless.json', 'modes.json', 'requests.json'].flatMap(name =>
    JSON.parse(readFileSync(new URL(name, fixtureRoot), 'utf8')));
  const callInputs = fixtures.map(({ call }) => [Object.hasOwn(call, 'protocol'), JSON.stringify(call)]);
  const python = process.env.TOKENFOLD_TEST_PARITY_PYTHON;
  const fromPython = python ? JSON.parse(execFileSync(python, ['-I', '-c', `
import json, sys
from tokenfold import _native
print(json.dumps([json.loads((_native._sdk_prepare_request_json if is_request else _native._sdk_prepare_json)(wire))
                  for is_request, wire in json.load(sys.stdin)]))
`], { input: JSON.stringify(callInputs), encoding: 'utf8' })) : undefined;
  assert.equal('prepare' in tf, false);
  assert.equal('prepareRequest' in tf, false);
  const addon = native();
  for (const [index, fixture] of fixtures.entries()) {
    const [isRequest, wire] = callInputs[index];
    const prepare = isRequest ? addon._sdkPrepareRequestJson : addon._sdkPrepareJson;
    const reply = JSON.parse(await prepare(wire));
    for (const [key, expected] of Object.entries(fixture.expected)) {
      assert.deepEqual(reply[key], expected, `${fixture.name}: ${key}`);
    }
    assert.equal(reply.receipt.schema_version, '2.2');
    assert.match(reply.receipt.feature_digest, /^[0-9a-f]{64}$/);
    if (reply.mode !== 'optimize') {
      assert.equal(reply.receipt.mode, reply.mode);
      assert.equal(reply.receipt.would_save ?? null, reply.would_save);
    }
    if (isRequest) assert.equal(reply.receipt.units.length, 1);
    withoutUnitTiming(reply);
    assert.deepEqual(withoutUnitTiming(JSON.parse(await prepare(wire))), reply);
    if (fromPython) assert.deepEqual(withoutUnitTiming(fromPython[index]), reply, fixture.name);
  }
});
