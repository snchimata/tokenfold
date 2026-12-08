import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import * as root from '../dist/index.js';
import * as sdk from '../dist/sdk.js';
import { InputError, Tokenfold, UnavailableError, prepare } from '../dist/sdk.js';

test('typed facade distinguishes text, data, and explicit requests', async () => {
  assert.equal(Object.hasOwn(root, 'prepare'), false); // switched only at paired cutover
  const source = '{ "rows" : [ 1, 2 ] }';
  assert.equal((await prepare(source, { mode: 'passthrough' })).output, source);
  const data = { messages: [{ role: 'tool', content: source }], model: 'business' };
  assert.deepEqual(JSON.parse((await prepare(data)).output), data);

  const metadata = { kept: [true] };
  const user = { role: 'user', content: 'keep  me' };
  const assistant = { role: 'assistant', content: null, tool_calls: [
    { id: 'call-1', type: 'function', function: { name: 'lookup', arguments: '{}' } },
  ] };
  const tool = { role: 'tool', tool_call_id: 'call-1', content: source };
  const request = { messages: [user, assistant, tool], model: 'gpt-4o', metadata };
  const tf = new Tokenfold({ mode: 'observe', format: 'text' });
  const observed = await tf.prepareRequest(request, { protocol: 'openai_chat' });
  assert.equal(observed.output, request);
  const applied = await tf.prepareRequest(request, { protocol: 'openai_chat', mode: 'optimize' });
  assert.equal(applied.changed, true);
  assert.equal(applied.output.messages[2].content, '{"rows":[1,2]}');
  assert.equal(applied.output.messages[0], user);
  assert.equal(applied.output.messages[1], assistant);
  assert.equal(applied.output.metadata, metadata);
  assert.equal(tool.content, source);
  assert.equal(applied.receipt.schema_version, '2.2');
  assert.equal(tf.stats().calls, 2);
  tf.close();
  await assert.rejects(tf.prepare('closed'), { name: 'UnavailableError', code: 'closed' });
});

test('typed facade refuses non-JSON and preserves native error codes', async () => {
  for (const invalid of [NaN, Infinity, 2 ** 53, 1n, new Set(), '\ud800']) {
    await assert.rejects(prepare({ invalid }), (err) =>
      err instanceof InputError && err.code === 'not_json' && err.retryable === false);
  }
  await assert.rejects(prepare('x', { requireTarget: true }), { name: 'InputError', code: 'bad_option' });
  assert.throws(() => new Tokenfold({ fidelity: 'reversible' }), (err) =>
    err instanceof UnavailableError && err.code === 'needs_store');
});

test('reads the off switch on each call', async () => {
  const prior = process.env.TOKENFOLD_SDK_OFF;
  const tf = new Tokenfold();
  try {
    process.env.TOKENFOLD_SDK_OFF = '1';
    const source = '{ "rows" : [ 1, 2 ] }';
    const decision = await tf.prepare(source);
    assert.deepEqual([decision.output, decision.reason], [source, 'env_off']);
  } finally {
    if (prior === undefined) delete process.env.TOKENFOLD_SDK_OFF;
    else process.env.TOKENFOLD_SDK_OFF = prior;
    tf.close();
  }
});

test('decision display and required budget do not publish content', async () => {
  const source = 'private fixture words '.repeat(30);
  const tf = new Tokenfold();
  try {
    const d = await tf.prepare(source, { mode: 'passthrough' });
    assert.match(String(d), /local tokens.*passthrough/);
    assert.doesNotMatch(String(d), /private fixture/);
    await assert.rejects(tf.prepare(source, { targetTokens: 1, requireTarget: true }), error =>
      error instanceof sdk.BudgetError && error.code === 'unmet' && !!error.receipt && !('output' in error));
  } finally {
    tf.close();
  }
});

test('retrieval is opt-in and counts explicit lookups', async () => {
  assert.equal(await sdk.restore('plain text'), 'plain text');
  const rows = Array.from({ length: 20 }, (_, i) => ({
    id: String(18446744073709551615n - BigInt(i)), detail: 'original record '.repeat(42),
  }));
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-facade-'));
  const tf = new Tokenfold({ store: true, namespace: 'facade', dataDir, fidelity: 'reversible', policy: { keepRatio: 0.4 } });
  try {
    const tool = tf.retrieveTool('openai_chat');
    assert.equal(tool.function.name, sdk.RETRIEVE_TOOL_NAME);
    const assistant = { role: 'assistant', tool_calls: [
      { id: 'call-1', type: 'function', function: { name: 'lookup', arguments: '{}' } },
    ] };
    const request = { model: 'gpt-4o', messages: [
      assistant, { role: 'tool', tool_call_id: 'call-1', content: JSON.stringify({ rows }) },
    ], tools: [tool] };
    const result = await tf.prepareRequest(request, { protocol: 'openai_chat' });
    assert.equal(result.output.tools, request.tools);
    const marked = JSON.parse(result.output.messages[1].content).rows;
    const index = marked.findIndex(row => '$tf_ref' in row);
    assert.notEqual(index, -1);
    const reference = JSON.stringify(marked[index].$tf_ref);
    assert.deepEqual(JSON.parse(await tf.restore(reference, { query: 'record' })), rows[index]);
    await assert.rejects(tf.restore(reference, { query: 'nonmatching' }), { name: 'MissingError', code: 'not_found' });
    assert.deepEqual(tf.stats().retrieval, { hit: 1, miss: 1, expired: 0 });
  } finally {
    tf.close();
    rmSync(dataDir, { recursive: true });
  }
  assert.throws(() => sdk.retrieveTool('unrecognized'), { name: 'InputError', code: 'bad_option' });
});
