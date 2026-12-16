import assert from 'node:assert/strict';
import { appendFileSync, existsSync, mkdtempSync, readFileSync, rmSync, truncateSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { stats, Tokenfold } from '../dist/index.js';

test('SDK ledger is explicit and exposes a separate historical window', async () => {
  const root = mkdtempSync(join(tmpdir(), 'tokenfold-node-ledger-'));
  const dataDir = join(root, 'local');
  const disabled = new Tokenfold({ dataDir });
  const client = new Tokenfold({ ledger: true, dataDir });
  const now = '{ "rows" : [ 1, 2, 3 ], "secretary" : "private-fixture-content" }';
  try {
    await disabled.prepare(now);
    assert.equal(Object.hasOwn(disabled.stats(), 'ledger'), false);
    assert.throws(() => stats({ since: '24h' }), { code: 'needs_ledger' });
    assert.equal(client.stats().ledger.recorded_calls, 0);
    assert.equal(existsSync(dataDir), false);

    const observed = await client.prepare(now, { format: 'json', mode: 'observe' });
    assert.ok(observed.would_save > 0);
    const path = join(dataDir, 'ledger.db');
    const contents = readFileSync(path, 'utf8');
    assert.ok(!contents.includes('private-fixture-content'));
    const row = JSON.parse(contents);
    assert.equal(row.surface, 'sdk');
    assert.equal(row.status, 'observed');
    assert.equal(row.project_hash, null);

    const timestamp = new Date(Date.now() - 3 * 86_400 * 1000).toISOString().replace(/\.\d+Z$/, 'Z');
    appendFileSync(path, `${JSON.stringify({ ...row, request_id: 'old', timestamp })}\n`);
    appendFileSync(path, `${JSON.stringify({ ...row, request_id: 'cli', surface: 'cli' })}\n`);
    const result = client.stats({ since: '24h' });
    assert.equal(result.calls, 1);
    assert.equal(result.ledger.recorded_calls, 1);
    assert.equal(result.ledger.observed_calls, 1);
    assert.equal(result.ledger.saved, 0);
    assert.equal(result.ledger.would_save, observed.would_save);
    assert.equal(result.ledger.window, '24h');
    assert.equal(client.stats().ledger.recorded_calls, 2);
    assert.throws(() => client.stats({ since: 'yesterday' }), { code: 'bad_option' });

    const reopened = new Tokenfold({ ledger: true, dataDir });
    try {
      assert.equal(reopened.stats().calls, 0);
      assert.equal(reopened.stats().ledger.recorded_calls, 2);
    } finally { reopened.close(); }
    writeFileSync(path, 'private malformed fixture');
    assert.throws(() => client.stats(), error => error.code === 'ledger_unavailable' && !error.message.includes('private'));
    truncateSync(path, 16 * 1024 * 1024 + 1);
    assert.throws(() => client.stats(), { code: 'ledger_unavailable' });
  } finally {
    client.close();
    disabled.close();
    rmSync(root, { recursive: true, force: true });
  }
});

test('estimated USD counts only applied savings and never reports a partial price', async () => {
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-node-cost-'));
  const client = new Tokenfold({ ledger: true, dataDir });
  const input = '{ "rows" : [ 1, 2, 3 ], "status" : "ready" }';
  const options = { format: 'json', model: 'gpt-4o' };
  const check = expected => {
    const snapshot = client.stats({ since: '24h' });
    for (const totals of [snapshot, snapshot.ledger]) {
      assert.equal(totals.saved_cost, expected);
      assert.equal(totals.saved_cost_basis, expected === null ? null : 'estimated');
    }
  };
  try {
    check(null);
    const observed = await client.prepare(input, { ...options, mode: 'observe' });
    assert.ok(observed.would_save > 0);
    check(null);
    const priced = await client.prepare(input, options);
    assert.ok(priced.saved > 0);
    check(priced.saved * 2500 / 1e9);
    const unpriced = await client.prepare(input, { format: 'json' });
    assert.ok(unpriced.saved > 0);
    check(null);
  } finally {
    client.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('aborts, unavailable host counters and the SDK off switch never append SDK rows', async () => {
  const root = mkdtempSync(join(tmpdir(), 'tokenfold-node-no-ledger-'));
  const dataDir = join(root, 'local');
  const client = new Tokenfold({ ledger: true, dataDir, counter() { throw Error('counter unavailable'); } });
  const original = process.env.TOKENFOLD_SDK_OFF;
  try {
    const controller = new AbortController();
    controller.abort();
    await assert.rejects(() => client.prepare('not sent', { signal: controller.signal }), { name: 'AbortError' });
    await client.prepare('unmeasured fallback');
    process.env.TOKENFOLD_SDK_OFF = '1';
    await client.prepare('off', { counter: null });
    assert.equal(client.stats().ledger.recorded_calls, 0);
    assert.equal(existsSync(dataDir), false);
  } finally {
    if (original === undefined) delete process.env.TOKENFOLD_SDK_OFF;
    else process.env.TOKENFOLD_SDK_OFF = original;
    client.close();
    rmSync(root, { recursive: true, force: true });
  }
});
