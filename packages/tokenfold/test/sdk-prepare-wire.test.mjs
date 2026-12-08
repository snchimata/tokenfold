import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import * as tf from '../dist/index.js';
import { native } from '../dist/native.js';

const fixtureRoot = new URL('../../../tests/fixtures/sdk-prepare/', import.meta.url);

test('private prepare matches the shared wire fixtures and optional installed Python', async () => {
  const fixtures = ['lossless.json', 'modes.json'].flatMap(name =>
    JSON.parse(readFileSync(new URL(name, fixtureRoot), 'utf8')));
  const python = process.env.TOKENFOLD_TEST_PARITY_PYTHON;
  const fromPython = python ? JSON.parse(execFileSync(python, ['-I', '-c', `
import json, sys
from tokenfold import _native
print(json.dumps([json.loads(_native._sdk_prepare_json(wire)) for wire in json.load(sys.stdin)]))
`], { input: JSON.stringify(fixtures.map(fixture => JSON.stringify(fixture.call))), encoding: 'utf8' })) : undefined;
  assert.equal('prepare' in tf, false);
  for (const [index, fixture] of fixtures.entries()) {
    const wire = JSON.stringify(fixture.call);
    const raw = await native()._sdkPrepareJson(wire);
    const reply = JSON.parse(raw);
    for (const [key, expected] of Object.entries(fixture.expected)) {
      assert.deepEqual(reply[key], expected, `${fixture.name}: ${key}`);
    }
    assert.equal(reply.receipt.schema_version, '2.2');
    assert.match(reply.receipt.feature_digest, /^[0-9a-f]{64}$/);
    if (reply.mode !== 'optimize') {
      assert.equal(reply.receipt.mode, reply.mode);
      assert.equal(reply.receipt.would_save ?? null, reply.would_save);
    }
    assert.equal(await native()._sdkPrepareJson(wire), raw);
    if (fromPython) assert.deepEqual(fromPython[index], reply, fixture.name);
  }
});
