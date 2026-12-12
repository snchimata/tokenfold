import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { InputError } from '../dist/sdk.js';
import { count, detect, parseReport } from '../dist/lowlevel.js';

const root = new URL('../../../tests/fixtures/', import.meta.url);
const fixture = (path) => readFileSync(new URL(path, root));

test('pinned counts and detector share the SDK fixtures', async () => {
  for (const row of JSON.parse(fixture('sdk-prepare/lowlevel.json'))) {
    assert.equal(detect(row.text), row.kind);
    assert.equal(detect(Buffer.from(row.text)), row.kind);
    assert.equal((await count(row.text)).tokens, row.o200k_base);
    for (const encoding of ['o200k_base', 'cl100k_base']) {
      assert.deepEqual(await count(row.text, { encoding }), { tokens: row[encoding], basis: 'exact' });
    }
  }
  assert.equal(detect(Uint8Array.of(0, 255)), 'binary');
});

test('report uses the archived reader', () => {
  for (const [suffix, version] of [['v1', '1.0'], ['v2', '2.0'], ['v2_1', '2.1'], ['v2_9', '2.9']]) {
    const data = fixture(`compression_report_${suffix}.json`);
    assert.equal(parseReport(data).schema_version, version);
    assert.deepEqual(parseReport(data.toString('utf8')), parseReport(data));
  }
  const archived = parseReport(fixture('compression_report_v1.json'));
  assert.equal(archived.preset, 'balanced');
  assert.equal(archived.retrieval, null);
  const future = parseReport(fixture('compression_report_v2_9.json'));
  assert.equal(future.compressed_tokens, 27);
  assert.equal(Object.hasOwn(future, 'future_optional'), false);
});

test('refuses invalid options and never echoes receipt content', async () => {
  await assert.rejects(count('probe', { encoding: 'not-installed' }), InputError);
  await assert.rejects(count('\ud800'), InputError);
  assert.throws(() => detect('\ud800'), InputError);
  assert.throws(() => parseReport(Uint8Array.of(255)), InputError);
  assert.throws(() => parseReport('{"schema_version":"private-test-fixture"}'), error =>
    error instanceof InputError && !error.message.includes('private-test-fixture'));
});

test('refuses top-level and nested unsafe report counts instead of rounding', () => {
  const current = fixture('compression_report_v2_9.json').toString('utf8');
  assert.throws(() => parseReport(current.replace('"original_tokens": 30', '"original_tokens": 9007199254740993')), InputError);
  const nested = current.replace('"warnings": []', '"warnings": [], "budget": {"status":"met",' +
    '"target_tokens":9007199254740993,"protected_floor":0,"achieved_tokens":10}');
  assert.throws(() => parseReport(nested), InputError);
});
