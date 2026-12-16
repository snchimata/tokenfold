import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { channel } from 'node:diagnostics_channel';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { runInNewContext } from 'node:vm';
import test from 'node:test';
import * as root from '../dist/index.js';
import * as sdk from '../dist/sdk.js';
import { native } from '../dist/native.js';
import { InputError, Tokenfold, UnavailableError, prepare } from '../dist/sdk.js';

test('doctor asynchronously reports private local checks and the live off switch', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-doctor-'));
  const data = join(dir, 'private-data-root-is-a-file');
  writeFileSync(data, 'unchanged');
  const original = { TOKENFOLD_DATA_DIR: process.env.TOKENFOLD_DATA_DIR, TOKENFOLD_SDK_OFF: process.env.TOKENFOLD_SDK_OFF };
  try {
    process.env.TOKENFOLD_DATA_DIR = data;
    process.env.TOKENFOLD_SDK_OFF = '1';
    const pending = root.doctor();
    assert.ok(pending instanceof Promise);
    const report = await pending;
    assert.deepEqual(report.checks.data_dir, { status: 'failed', reason: 'not_directory' });
    assert.equal(report.sdk_off, true);
    assert.equal(report.runtime.name, 'node');
    assert.ok(report.runtime.version);
    assert.ok(report.native_version);
    for (const key of ['proxy', 'tls', 'agent']) {
      assert.deepEqual(report.checks[key], { status: 'not_run', reason: 'cli_only' });
    }
    assert.ok(!JSON.stringify(report).includes('private-data-root-is-a-file'));
    process.env.TOKENFOLD_SDK_OFF = '0';
    assert.equal((await root.doctor()).sdk_off, false);
    const tf = new root.Tokenfold({ store: true, dataDir: dir });
    try {
      const local = await tf.doctor();
      assert.equal(local.sdk_off, false);
      assert.deepEqual(local.checks.data_dir, { status: 'ok' });
      assert.deepEqual(local.checks.store, { status: 'not_run', reason: 'not_created' });
    } finally { tf.close(); }
    assert.deepEqual(readdirSync(dir), ['private-data-root-is-a-file']);
    assert.equal(readFileSync(data, 'utf8'), 'unchanged');
  } finally {
    for (const [key, value] of Object.entries(original)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    rmSync(dir, { recursive: true, force: true });
  }
});

function protectionBody() {
  const assistant = (...names) => ({ role: 'assistant', tool_calls: names.map(name =>
    ({ type: 'function', id: name, function: { name, arguments: '{}' } })) });
  const result = name => ({ role: 'tool', tool_call_id: name, content: '{ "rows" : [ 1, 2, 3, 4, 5 ] }' });
  return { model: 'gpt-4o', messages: [
    assistant('one', 'two'), result('one'), result('two'), assistant('three'), result('three'),
  ] };
}

test('protect combines immutable unit decisions, preserves parallel batches, and counts one call', async () => {
  const units = [], receipts = [];
  const tf = new Tokenfold({ policy: { deadlineMs: 3000 }, onReceipt: r => receipts.push(r),
    protect(unit) { units.push(unit); return unit.tool === 'one'; } });
  try {
    const body = protectionBody();
    const forwarded = [];
    const options = { protocol: 'openai_chat', protect(unit) { forwarded.push(unit.tool); return false; } };
    const first = await tf.prepareRequest(body, options);
    assert.deepEqual(forwarded, ['two', 'three']);
    assert.equal(tf.stats().calls, 1);
    assert.equal(receipts.length, 1);
    assert.deepEqual(units, ['one', 'two', 'three'].map(tool => ({
      role: 'tool', tool, kind: 'json_text', size: Buffer.byteLength(body.messages[1].content),
    })));
    assert.ok(units.every(Object.isFrozen));
    assert.equal(first.output.messages[1], body.messages[1]);
    assert.equal(first.output.messages[2], body.messages[2]);
    assert.equal(first.output.messages[4].content, '{"rows":[1,2,3,4,5]}');
    const all = await tf.prepareRequest(body, { ...options, protect: unit => unit.tool === 'three' });
    assert.equal(all.changed, false);
    assert.equal(all.output, body);
    assert.equal(tf.stats().calls, 2);
    for (const protectAll of [true, false]) {
      const mutable = protectionBody();
      const result = await tf.prepareRequest(mutable, { protocol: 'openai_chat', protect() {
        mutable.messages[1].content = 'mutated';
        return protectAll;
      } });
      assert.equal(result.changed, !protectAll);
      assert.deepEqual(result.output, protectAll ? body : first.output);
    }
  } finally { tf.close(); }
});

test('protect failures do not expose input or start accounting, counters, or receipts', async () => {
  const seen = [];
  const tf = new Tokenfold({ policy: { deadlineMs: 3000 }, onReceipt: () => seen.push('receipt'),
    counter() { seen.push('counter'); return [10, 'exact']; } });
  const body = protectionBody(), protocol = 'openai_chat';
  try {
    for (const protect of [42, () => 'yes', () => { throw Error('private'); }, async () => { throw Error('private'); }]) {
      await assert.rejects(tf.prepareRequest(body, { protocol, protect }), error =>
        error instanceof InputError && error.code === 'bad_option' && !error.message.includes('private'));
    }
    await assert.rejects(tf.prepareRequest(body, { protocol, get protect() {
      seen.push('getter'); return () => true;
    } }), { code: 'bad_option' });
    const controller = new AbortController(), reason = Error('cancelled during protection');
    await assert.rejects(tf.prepareRequest(body, { protocol, signal: controller.signal,
      protect() { controller.abort(reason); return false; } }), error => error === reason);
    assert.deepEqual(seen, []);
    assert.equal(tf.stats().calls, 0);
  } finally { tf.close(); }
});

test('public Chat tool text-part arrays patch only eligible text', async () => {
  const tf = new root.Tokenfold({ policy: { deadlineMs: 3000 } });
  const options = { protocol: 'openai_chat' };
  const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
  const first = { type: 'text', text: original, vendor: { note: 'keep metadata' } };
  const second = { type: 'text', text: 'Keep this note.' };
  const tools = [{ type: 'function', function: { name: 'lookup' } }];
  const body = { model: 'gpt-4o', tools, messages: [
    { role: 'user', content: 'offline fixture' },
    { role: 'assistant', tool_calls: [{ type: 'function', id: 'one', function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'one', content: [first, second] },
  ] };
  try {
    const d = await tf.prepareRequest(body, options);
    assert.equal(d.changed, true);
    const parts = d.output.messages[2].content;
    assert.equal(parts[0].text, '{"rows":[1,2,3,4,5]}');
    assert.equal(parts[0].vendor, first.vendor);
    assert.equal(parts[1], second);
    assert.equal(first.text, original);
    assert.equal(d.output.messages[0], body.messages[0]);
    assert.equal(d.output.messages[1], body.messages[1]);
    assert.equal(d.output.tools, tools);
    assert.deepEqual(d.receipt.units.map(unit => unit.path), ['/messages/2/content/0/text']);

    const fixed = await tf.prepareRequest(d.output, options);
    assert.equal(fixed.changed, false);
    assert.equal(fixed.output, d.output);
    for (const refused of [
      { ...second, prompt_cache_breakpoint: null },
      { ...second, type: 'input_audio' },
      { ...second, text: false },
    ]) {
      const request = { ...body, messages: [
        ...body.messages.slice(0, 2), { ...body.messages[2], content: [first, refused] },
      ] };
      const kept = await tf.prepareRequest(request, options);
      assert.equal(kept.changed, false);
      assert.equal(kept.output, request);
    }
  } finally { tf.close(); }
});

test('a tool-text patch preserves signed zero in unchanged provider objects', async () => {
  const tf = new root.Tokenfold({ policy: { deadlineMs: 3000 } });
  const options = { protocol: 'openai_chat' };
  const metadata = { nested: [{ debit: -0, credit: 0 }] };
  const sibling = { type: 'text', text: 'Keep this note.', vendor: { values: [-0, 0] } };
  const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
  const content = [{ type: 'text', text: original, vendor: metadata }, sibling];
  const body = { model: 'gpt-4o', metadata, messages: [
    { role: 'user', content: 'offline fixture' },
    { role: 'assistant', tool_calls: [{ type: 'function', id: 'one', function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'one', content },
  ] };
  try {
    const decision = await tf.prepareRequest(body, options);
    assert.equal(decision.changed, true);
    const [edited, kept] = decision.output.messages[2].content;
    assert.equal(edited.text, '{"rows":[1,2,3,4,5]}');
    assert.deepEqual([decision.output.metadata.nested[0].debit, kept.vendor.values[0]], [-0, -0]);
    assert.deepEqual([decision.output.metadata.nested[0].credit, kept.vendor.values[1]], [0, 0]);
    assert.equal(decision.output.metadata, metadata);
    assert.equal(edited.vendor, metadata);
    assert.equal(kept, sibling);
    assert.equal(content[0].text, original);

    const fixed = await tf.prepareRequest(decision.output, options);
    assert.equal(fixed.changed, false);
    assert.equal(fixed.output, decision.output);
  } finally { tf.close(); }
});

test('non-JSON Chat tool text is kept without counting or writes', async () => {
  const opaque = 2n ** 63n;
  const body = { model: 'gpt-4o', messages: [
    { role: 'assistant', tool_calls: [{ id: 'one', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'one', content: [
      { type: 'text', text: '{ "rows": [ 1, 2, 3 ] }' },
      { type: 'text', text: opaque },
    ] },
  ] };
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-opaque-unit-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const receipts = [], counted = [];
  const counter = action => {
    counted.push(action);
    throw new Error('no complete JSON request to count');
  };
  const options = { protocol: 'openai_chat', counter };
  try {
    const before = readdirSync(dataDir, { recursive: true });
    const d = await tf.prepareRequest(body, { ...options, onReceipt: receipt => receipts.push(receipt) });
    assert.equal(d.output, body);
    assert.equal(d.changed, false);
    assert.equal(d.exact, false);
    assert.equal(d.reason, 'not_json');
    assert.deepEqual([d.tokens_before, d.tokens_after, d.saved, d.would_save], [null, null, null, null]);
    assert.equal(d.receipt.bypass.reason, 'not_json');
    assert.deepEqual(d.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
    assert.equal(receipts.length, 1);
    assert.equal(receipts[0].request_id, d.receipt.request_id);
    assert.equal(tf.stats().calls, 1);
    assert.equal(tf.stats().skips.not_json, 1);

    await assert.rejects(tf.prepareRequest(body, { ...options, targetTokens: 100, requireTarget: true }),
      err => err instanceof root.BudgetError && err.code === 'unknown' &&
        err.receipt.sdk_accounting.output.basis === 'unavailable');
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);

    await assert.rejects(tf.prepare(opaque), { code: 'not_json' });
    await assert.rejects(tf.prepareRequest({ model: opaque, messages: [] }, options), { code: 'not_json' });
    const orphan = { ...body, messages: [{ ...body.messages[1], tool_call_id: 'unmatched' }] };
    await assert.rejects(tf.prepareRequest(orphan, options), { code: 'not_json' });
    const mixedInvalid = { ...body, messages: [body.messages[0], { ...body.messages[1], content: [
      { type: 'text', text: NaN },
      { type: 'text', text: { nested: opaque } },
    ] }] };
    await assert.rejects(tf.prepareRequest(mixedInvalid, options), { code: 'not_json' });
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('non-JSON Anthropic tool text requires a link and is kept without counting or writes', async () => {
  const opaque = 2n ** 63n;
  const call = { type: 'tool_use', id: 'one', name: 'lookup', input: {} };
  const result = { type: 'tool_result', tool_use_id: 'one', content: [
    { type: 'text', text: '{ "rows": [ 1, 2, 3 ] }' },
    { type: 'text', text: opaque },
  ] };
  const note = { type: 'text', text: 'Keep this user note' };
  const request = (calls, results) => ({ model: 'claude-sonnet-4-6', max_tokens: 256, messages: [
    { role: 'assistant', content: calls },
    { role: 'user', content: results },
  ] });
  const body = request([call], [result, note]);
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-opaque-anthropic-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const counted = [], receipts = [];
  const counter = action => {
    counted.push(action);
    throw new Error('opaque request must not be counted');
  };
  const opts = { protocol: 'anthropic_messages', counter };
  try {
    const before = readdirSync(dataDir, { recursive: true });
    const decision = await tf.prepareRequest(body, { ...opts, onReceipt: receipt => receipts.push(receipt) });
    assert.equal(decision.output, body);
    assert.equal(decision.changed, false);
    assert.equal(decision.exact, false);
    assert.equal(decision.reason, 'not_json');
    assert.deepEqual([decision.tokens_before, decision.tokens_after], [null, null]);
    assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
    assert.equal(receipts.length, 1);
    assert.equal(tf.stats().skips.not_json, 1);
    await assert.rejects(tf.prepareRequest(body, { ...opts, targetTokens: 100, requireTarget: true }),
      err => err instanceof root.BudgetError && err.code === 'unknown');
    for (const invalid of [
      request([call], [{ ...result, tool_use_id: 'missing' }, note]),
      request([call, { ...call, id: 'two' }], [result, note]),
      request([call], [note, result]),
      request([call], [{ ...note, text: opaque }]),
    ]) {
      await assert.rejects(tf.prepareRequest(invalid, opts), { code: 'not_json' });
    }
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('non-JSON Responses tool text requires a complete local mixed batch', async () => {
  const calls = [
    { type: 'function_call', call_id: 'func', name: 'lookup', arguments: '{}' },
    { type: 'custom_tool_call', call_id: 'custom', name: 'query', input: 'ordinary grammar' },
  ];
  const note = { type: 'message', role: 'user', content: [
    { type: 'input_text', text: 'Keep the unrelated message' },
  ] };
  const request = input => ({ model: 'gpt-4o', previous_response_id: 'resp_history', input });
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-opaque-responses-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const counted = [], receipts = [];
  const counter = action => {
    counted.push(action);
    throw new Error('opaque request must not be counted');
  };
  const opts = { protocol: 'openai_responses', counter };
  try {
    const before = readdirSync(dataDir, { recursive: true });
    for (const target of [0, 1]) {
      const outputs = calls.map(({ type, call_id }, index) => ({
        type: type + '_output', call_id, status: 'completed', output: [
          { type: 'input_text', text: '{ "rows": [ 1, 2, 3 ] }' },
          { type: 'input_text', text: index === target ? 2n ** 63n : 'Other text' },
        ],
      }));
      const body = request([...calls, ...outputs, note]);
      const skips = tf.stats().skips.not_json ?? 0;
      const decision = await tf.prepareRequest(body, { ...opts, onReceipt: receipt => receipts.push(receipt) });
      assert.equal(decision.output, body);
      assert.equal(decision.changed, false);
      assert.equal(decision.exact, false);
      assert.equal(decision.reason, 'not_json');
      assert.deepEqual([decision.tokens_before, decision.tokens_after], [null, null]);
      assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
      assert.equal(receipts.at(-1).request_id, decision.receipt.request_id);
      assert.equal(tf.stats().skips.not_json, skips + 1);
      await assert.rejects(tf.prepareRequest(body, { ...opts, targetTokens: 100, requireTarget: true }),
        err => err instanceof root.BudgetError && err.code === 'unknown');

      const mismatched = outputs.slice();
      mismatched[target] = { ...outputs[target], type: outputs[1 - target].type };
      for (const invalid of [
        request([...calls, ...mismatched]),
        request([...calls, outputs[target]]),
        request([...calls, outputs[0], note, outputs[1]]),
        request([outputs[target]]), // Continuation alone cannot prove local linkage.
      ]) {
        await assert.rejects(tf.prepareRequest(invalid, opts), { code: 'not_json' });
      }
    }
    assert.equal(receipts.length, 2);
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('multiple opaque slots are bounded to one tool result', async () => {
  const body = (protocol, values) => {
    const kind = protocol === 'openai_responses' ? 'input_text' : 'text';
    const parts = ['{"kept":true}', null, ...values].map(text => ({ type: kind, text }));
    if (protocol === 'openai_responses') return { model: 'gpt-4o', input: [
      { type: 'function_call', call_id: 'one', name: 'lookup', arguments: '{}' },
      { type: 'custom_tool_call', call_id: 'two', name: 'lookup', input: 'grammar' },
      { type: 'function_call_output', call_id: 'one', output: 'ordinary' },
      { type: 'custom_tool_call_output', call_id: 'two', output: parts },
    ] };
    if (protocol === 'anthropic_messages') return { model: 'claude-sonnet-4-6', max_tokens: 256, messages: [
      { role: 'assistant', content: [{ type: 'tool_use', id: 'one', name: 'lookup', input: {} }] },
      { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'one', content: parts }] },
    ] };
    return { model: 'gpt-4o', messages: [
      { role: 'assistant', tool_calls: [{ id: 'one', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
      { role: 'tool', tool_call_id: 'one', content: parts },
    ] };
  };
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-opaque-many-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const wires = [], counted = [], receipts = [];
  const values = Array.from({ length: 16 }, (_, i) => i % 2 ? 2n ** 63n : NaN);
  const counter = action => {
    counted.push(action);
    throw new Error('opaque request must not be counted');
  };
  const proto = native()._SdkClient.prototype;
  const original = proto.prepareRequestJson;
  try {
    proto.prepareRequestJson = function (wire, ...args) {
      wires.push(JSON.parse(wire));
      return original.call(this, wire, ...args);
    };
    const before = readdirSync(dataDir, { recursive: true });
    for (const [protocol, prefix] of [['openai_chat', [1]], ['anthropic_messages', [1, 0]], ['openai_responses', [3]]]) {
      const options = { protocol, counter };
      const request = body(protocol, values);
      const decision = await tf.prepareRequest(request, { ...options, onReceipt: receipt => receipts.push(receipt) });
      assert.equal(decision.output, request);
      assert.equal(decision.changed, false);
      assert.equal(decision.reason, 'not_json');
      assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
      assert.deepEqual(wires.at(-1).opaque_tool_slots, values.map((_, index) => [...prefix, index + 2]));
      assert.deepEqual(JSON.parse(wires.at(-1).request), body(protocol, Array(16).fill(null)));
      await assert.rejects(tf.prepareRequest(request, { ...options, targetTokens: 100, requireTarget: true }),
        err => err instanceof root.BudgetError && err.code === 'unknown');
      const wireCount = wires.length;
      for (const invalid of [body(protocol, [...values, Infinity]), { ...request, metadata: 1n }]) {
        await assert.rejects(tf.prepareRequest(invalid, options), { code: 'not_json' });
        assert.equal(wires.length, wireCount);
      }
    }
    const twoResults = body('openai_chat', [NaN]);
    const first = twoResults.messages[0].tool_calls[0];
    twoResults.messages[0].tool_calls.push({ ...first, id: 'two' });
    twoResults.messages.push({ role: 'tool', tool_call_id: 'unlinked', content: [{ type: 'text', text: 1n }] });
    await assert.rejects(tf.prepareRequest(twoResults, { protocol: 'openai_chat', counter }), { code: 'not_json' });
    assert.equal(receipts.length, 3);
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally {
    proto.prepareRequestJson = original;
    tf.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

function opaqueCrossResultBody(protocol, scalar, second, third, finalId = 'three') {
    const parts = (type, values) => [null, ...values].map(text => ({ type, text }));
    if (protocol === 'openai_responses') return { model: 'gpt-4o', input: [
      { type: 'function_call', call_id: 'one', name: 'lookup', arguments: '{}' },
      { type: 'custom_tool_call', call_id: 'two', name: 'lookup', input: 'grammar' },
      { type: 'function_call_output', call_id: 'one', output: scalar },
      { type: 'custom_tool_call_output', call_id: 'two', output: parts('input_text', second) },
      { type: 'function_call', call_id: 'three', name: 'lookup', arguments: '{}' },
      { type: 'function_call_output', call_id: finalId, output: parts('input_text', third) },
    ] };
    if (protocol === 'anthropic_messages') {
      const assistant = (...ids) => ({ role: 'assistant', content: ids.map(id => (
        { type: 'tool_use', id, name: 'lookup', input: {} })) });
      const result = (tool_use_id, content) => ({ type: 'tool_result', tool_use_id, content });
      return { model: 'claude-sonnet-4-6', max_tokens: 256, messages: [
        assistant('one', 'two'),
        { role: 'user', content: [result('one', scalar), result('two', parts('text', second))] },
        assistant('three'),
        { role: 'user', content: [result(finalId, parts('text', third))] },
      ] };
    }
    const assistant = (...ids) => ({ role: 'assistant', tool_calls: ids.map(id => (
      { id, type: 'function', function: { name: 'lookup', arguments: '{}' } })) });
    return { model: 'gpt-4o', messages: [
      assistant('one', 'two'),
      { role: 'tool', tool_call_id: 'one', content: scalar },
      { role: 'tool', tool_call_id: 'two', content: parts('text', second) },
      assistant('three'),
      { role: 'tool', tool_call_id: finalId, content: parts('text', third) },
    ] };
}

test('opaque slots span linked results under one request cap', async () => {
  const body = opaqueCrossResultBody;
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-opaque-cross-result-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const wires = [], counted = [];
  const proto = native()._SdkClient.prototype;
  const original = proto.prepareRequestJson;
  const counter = action => {
    counted.push(action);
    throw new Error('opaque request must not be counted');
  };
  try {
    proto.prepareRequestJson = function (wire, ...args) {
      wires.push(JSON.parse(wire));
      return original.call(this, wire, ...args);
    };
    const before = readdirSync(dataDir, { recursive: true });
    for (const [protocol, first, second, third] of [
      ['openai_chat', [1], [2], [4]],
      ['anthropic_messages', [1, 0], [1, 1], [3, 0]],
      ['openai_responses', [2], [3], [5]],
    ]) {
      const opts = { protocol, counter };
      const scalar = 2n ** 63n, a = Array(7).fill(NaN), b = Array(8).fill(Infinity);
      const request = body(protocol, scalar, a, b);
      const decision = await tf.prepareRequest(request, opts);
      assert.equal(decision.output, request);
      assert.equal(decision.changed, false);
      assert.equal(decision.reason, 'not_json');
      assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
      const slots = [
        [...first, null],
        ...Array.from({length: 7}, (_, index) => [...second, index + 1]),
        ...Array.from({length: 8}, (_, index) => [...third, index + 1]),
      ];
      assert.deepEqual(wires.at(-1).opaque_tool_slots, slots);
      const values = [scalar, ...a, ...b];
      for (const [i, slot] of slots.entries()) {
        const content = protocol === 'openai_responses' ? request.input[slot[0]].output :
          protocol === 'anthropic_messages' ? request.messages[slot[0]].content[slot[1]].content :
          request.messages[slot[0]].content;
        const part = slot.at(-1);
        assert.equal(part === null ? content : content[part].text, values[i]);
      }
      assert.deepEqual(JSON.parse(wires.at(-1).request), body(protocol, null, Array(7).fill(null), Array(8).fill(null)));
      await assert.rejects(tf.prepareRequest(request, { ...opts, targetTokens: 100, requireTarget: true }),
        err => err instanceof root.BudgetError && err.code === 'unknown');

      const wireCount = wires.length;
      await assert.rejects(tf.prepareRequest(body(protocol, 1n, Array(8).fill(NaN), Array(8).fill(NaN)), opts),
        { code: 'not_json' });
      assert.equal(wires.length, wireCount);
      await assert.rejects(tf.prepareRequest(body(protocol, 1n, [NaN], [NaN], 'unlinked'), opts),
        { code: 'not_json' });
    }
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally {
    proto.prepareRequestJson = original;
    tf.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('Node dates and typed byte views stay opaque in verified tool results', async () => {
  const body = opaqueCrossResultBody;
  const touched = [];
  const poison = name => () => {
    touched.push(name);
    throw new Error('do not inspect a host value');
  };
  const date = new Date('2042-03-19T04:05:06.000Z');
  const buffer = Buffer.from('fixture-raw-byte-canary');
  const bytes = new Uint8Array([83, 52, 47]);
  for (const value of [date, buffer, bytes]) {
    Object.defineProperty(value, 'toJSON', { get: poison('toJSON') });
    Object.defineProperty(value, 'constructor', { get: poison('constructor') });
    Object.defineProperty(value, Symbol.toStringTag, { get: poison('toStringTag') });
    Object.defineProperty(value, Symbol.iterator, { get: poison('iterator') });
  }
  class Unsupported {
    get toJSON() { return poison('unknown class')(); }
  }
  class UnsupportedArray extends Array {
    get toJSON() { return poison('array subclass')(); }
  }
  const proxied = new Proxy(date, { getPrototypeOf: poison('proxy prototype') });
  const proxiedPrototype = Object.create(new Proxy({}, { getPrototypeOf: poison('prototype chain') }));
  const revoked = Proxy.revocable(buffer, {});
  revoked.revoke();
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-branded-opaque-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const counted = [], wires = [];
  const counter = action => {
    counted.push(action);
    throw new Error('opaque request must not be counted');
  };
  const proto = native()._SdkClient.prototype;
  const original = proto.prepareRequestJson;
  try {
    proto.prepareRequestJson = function (wire, ...args) {
      wires.push(wire);
      return original.call(this, wire, ...args);
    };
    const before = readdirSync(dataDir, { recursive: true });
    for (const [protocol, first, second, third] of [
      ['openai_chat', [1], [2], [4]],
      ['anthropic_messages', [1, 0], [1, 1], [3, 0]],
      ['openai_responses', [2], [3], [5]],
    ]) {
      const options = { protocol, counter };
      const request = body(protocol, date, [buffer], [bytes]);
      const decision = await tf.prepareRequest(request, options);
      assert.equal(decision.output, request);
      assert.equal(decision.changed, false);
      assert.equal(decision.reason, 'not_json');
      assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
      const wire = wires.at(-1);
      const projected = JSON.parse(wire);
      const slots = [[...first, null], [...second, 1], [...third, 1]];
      assert.deepEqual(projected.opaque_tool_slots, slots);
      assert.deepEqual(JSON.parse(projected.request), body(protocol, null, [null], [null]));
      assert.doesNotMatch(wire + JSON.stringify(decision.receipt), /2042-03-19|fixture-raw-byte-canary/);
      for (const [index, slot] of slots.entries()) {
        const content = protocol === 'openai_responses' ? request.input[slot[0]].output :
          protocol === 'anthropic_messages' ? request.messages[slot[0]].content[slot[1]].content :
          request.messages[slot[0]].content;
        assert.equal(slot.at(-1) === null ? content : content[slot.at(-1)].text, [date, buffer, bytes][index]);
      }
      await assert.rejects(tf.prepareRequest(request, { ...options, targetTokens: 100, requireTarget: true }),
        err => err instanceof root.BudgetError && err.code === 'unknown');

      const wireCount = wires.length;
      for (const invalid of [
        ...[proxied, revoked.proxy, proxiedPrototype, Object.create(Date.prototype), new Unsupported(), new UnsupportedArray(),
          runInNewContext('({ plain: true })'), { nested: buffer }].map(value => body(protocol, value, [bytes], [])),
        { ...request, metadata: date },
      ]) {
        await assert.rejects(tf.prepareRequest(invalid, options), { code: 'not_json' });
        assert.equal(wires.length, wireCount);
      }
    }
    for (const value of [date, buffer, bytes]) {
      await assert.rejects(tf.prepare(value), { code: 'not_json' });
    }
    assert.deepEqual(touched, []);
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally {
    proto.prepareRequestJson = original;
    tf.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('Node branded values with plain prototypes are not serialized', async t => {
  const date = Object.setPrototypeOf(new Date('2042-03-19T04:05:06.000Z'), null);
  const bytes = Object.setPrototypeOf(new Uint8Array([83, 52, 47]), Object.prototype);
  const tf = new root.Tokenfold();
  try {
    await t.test('standalone refuses the branded values', async () => {
      for (const value of [date, bytes]) {
        await assert.rejects(tf.prepare(value), { code: 'not_json' });
      }
    });
    await t.test('linked tool slots retain the originals without counting them', async t => {
      const protocol = 'openai_chat';
      const request = opaqueCrossResultBody(protocol, date, [bytes], []);
      const counted = [];
      const proto = native()._SdkClient.prototype;
      const original = proto.prepareRequestJson;
      const wires = [];
      t.mock.method(proto, 'prepareRequestJson', function (wire, ...args) {
        wires.push(JSON.parse(wire));
        return original.call(this, wire, ...args);
      });
      const decision = await tf.prepareRequest(request, {
        protocol, counter: action => { counted.push(action); return [1, 'exact']; },
      });
      assert.equal(decision.reason, 'not_json');
      assert.equal(decision.changed, false);
      assert.equal(decision.output, request);
      assert.equal(request.messages[1].content, date);
      assert.equal(request.messages[2].content[1].text, bytes);
      assert.deepEqual(counted, []);
      assert.deepEqual(wires[0].opaque_tool_slots, [[1, null], [2, 1]]);
      assert.deepEqual(JSON.parse(wires[0].request), opaqueCrossResultBody(protocol, null, [null], []));
    });
  } finally { tf.close(); }
});

test('opaque scalar tool text is kept without counting or writes', async () => {
  const chat = (text, call_id = 'one') => ({ model: 'gpt-4o', messages: [
    { role: 'assistant', tool_calls: [{ id: 'one', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: call_id, content: text },
  ] });
  const messages = (text, call_id = 'one') => ({ model: 'claude-sonnet-4-6', max_tokens: 256, messages: [
    { role: 'assistant', content: [{ type: 'tool_use', id: 'one', name: 'lookup', input: {} }] },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: call_id, content: text }] },
  ] });
  const responses = (text, id, target = 0) => ({ model: 'gpt-4o', previous_response_id: 'history', input: [
    { type: 'function_call', call_id: 'one', name: 'lookup', arguments: '{}' },
    { type: 'custom_tool_call', call_id: 'two', name: 'lookup', input: 'grammar' },
    { type: 'function_call_output', call_id: target === 0 ? id ?? 'one' : 'one', output: target === 0 ? text : 'ordinary' },
    { type: 'custom_tool_call_output', call_id: target === 1 ? id ?? 'two' : 'two', output: target === 1 ? text : 'ordinary' },
  ] });
  const cases = [
    ['openai_chat', chat, 2n ** 63n],
    ['anthropic_messages', messages, NaN],
    ['openai_responses', responses, Infinity],
    ['openai_responses', (text, id) => responses(text, id, 1), 2n ** 63n],
  ];
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-opaque-scalar-'));
  const tf = new root.Tokenfold({ store: true, dataDir });
  const counted = [];
  const counter = action => {
    counted.push(action);
    throw new Error('opaque scalar must not be counted');
  };
  try {
    const before = readdirSync(dataDir, { recursive: true });
    for (const [protocol, body, opaque] of cases) {
      const request = body(opaque);
      const options = { protocol, counter };
      const decision = await tf.prepareRequest(request, options);
      assert.equal(decision.output, request);
      assert.equal(decision.changed, false);
      assert.equal(decision.reason, 'not_json');
      assert.deepEqual(decision.receipt.sdk_accounting.output, { tokens: null, basis: 'unavailable' });
      await assert.rejects(tf.prepareRequest(request, { ...options, targetTokens: 100, requireTarget: true }),
        err => err instanceof root.BudgetError && err.code === 'unknown');
      for (const invalid of [body(opaque, 'missing'), body({ nested: opaque }), { ...request, metadata: opaque }]) {
        await assert.rejects(tf.prepareRequest(invalid, options), { code: 'not_json' });
      }
      const ordinary = body(null);
      const kept = await tf.prepareRequest(ordinary, { protocol, policy: { deadlineMs: 0 } });
      assert.equal(kept.output, ordinary);
      assert.notEqual(kept.reason, 'not_json');
    }
    assert.deepEqual(counted, []);
    assert.deepEqual(readdirSync(dataDir, { recursive: true }), before);
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('opaque Chat fallback rejects sparse arrays before reading any holes', async () => {
  const tool = { role: 'tool', tool_call_id: 'one', content: [{ type: 'text', text: 1n }] };
  const sparseMessages = [];
  sparseMessages[4] = tool;
  const sparseParts = [];
  sparseParts[4] = tool.content[0];
  const cases = [
    [sparseMessages, sparseMessages],
    [[{ ...tool, content: sparseParts }], sparseParts],
  ];
  const tf = new root.Tokenfold();
  const getDescriptor = Object.getOwnPropertyDescriptor;
  try {
    for (const [messages, sparse] of cases) {
      let holes = 0;
      let pending;
      Object.getOwnPropertyDescriptor = (object, key) => {
        const descriptor = getDescriptor(object, key);
        if (object === sparse && !descriptor) holes++;
        return descriptor;
      };
      try {
        // The projection runs synchronously before the promise crosses into native code.
        pending = tf.prepareRequest({ model: 'gpt-4o', messages }, { protocol: 'openai_chat' });
      } finally { Object.getOwnPropertyDescriptor = getDescriptor; }
      await assert.rejects(pending, { code: 'not_json' });
      assert.equal(holes, 0);
    }
  } finally { tf.close(); }
});

test('explicit provider restore expands line blocks without using the retrieval store', async () => {
  const repeated = Array.from({length: 24}, (_, i) => `Dispatch ${i} reconciled the latest inventory manifest.\r\n`).join('');
  const protocol = 'openai_chat';
  const body = {model:'gpt-4o', messages: ['first', 'later'].flatMap(id => [
    {role:'assistant', tool_calls:[{id, type:'function', function:{name:'inventory', arguments:'{}'}}]},
    {role:'tool', tool_call_id:id, content:`${id}\n${repeated}end ${id}`},
  ])};
  const tf = new Tokenfold({query:'never matches an ordinary restore'});
  try {
    const d = await tf.prepareRequest(body, {protocol, compressors:['cross_turn_dedup']});
    const framed = JSON.stringify(d.output);
    assert.ok(framed.includes('[tf-dedup:v=2:ref='));
    assert.equal(await tf.restore(framed, {protocol}), JSON.stringify(body));
    assert.equal(await sdk.restore(framed), framed);
    assert.deepEqual(tf.stats().retrieval, {hit:0, miss:0, expired:0});
    await assert.rejects(tf.restore(framed, {protocol, query:'inventory'}), {code:'bad_option'});
    await assert.rejects(tf.restore(framed, {protocol:'unsupported'}), {code:'bad_option'});
    const priorOff = process.env.TOKENFOLD_SDK_OFF;
    try {
      process.env.TOKENFOLD_SDK_OFF = '1';
      assert.equal(await tf.restore(framed, {protocol}), framed);
    } finally {
      if (priorOff === undefined) delete process.env.TOKENFOLD_SDK_OFF;
      else process.env.TOKENFOLD_SDK_OFF = priorOff;
    }
  } finally { tf.close(); }
});

test('SDK counts a protected tool skip even when an independent result compresses', async () => {
  const canary = 'ghp_' + 'Ab3'.repeat(12);
  const store = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-protected-stats-'));
  const tf = new Tokenfold({store:true, dataDir:store});
  const secret = JSON.stringify({value:canary}), safe = '{ "items" : [ 1, 2, 3, 4, 5 ] }';
  const body = {model:'gpt-4o', tools:[tf.retrieveTool('openai_chat')],
    messages:[{role:'user', content:'offline fixture'}, ...[secret, secret, safe].flatMap((content, i) => [
      {role:'assistant', tool_calls:[{type:'function', id:String(i), function:{name:'read', arguments:'{}'}}]},
      {role:'tool', tool_call_id:String(i), content},
    ])]};
  const events = [];
  const diagnostics = channel('tokenfold:sdk:skip');
  const listener = event => events.push(event);
  diagnostics.subscribe(listener);
  try {
    const opts = {protocol:'openai_chat', fidelity:'reversible'};
    const d = await tf.prepareRequest(body, opts);
    assert.equal(d.changed, true);
    assert.equal(d.output.messages[2].content, secret);
    assert.equal(d.output.messages[4].content, secret);
    assert.notEqual(d.output.messages[6].content, safe);
    assert.equal(d.receipt.units.filter(unit => unit.skip_reason === 'secret_detected').length, 2);
    assert.equal(tf.stats().skips.secret_detected, 1);
    assert.deepEqual(events, [{reason:'secret_detected'}]);
    const observed = await tf.prepareRequest(body, {...opts, mode:'observe'});
    assert.equal(observed.output, body);
    assert.equal(tf.stats().skips.secret_detected, 2);
    assert.deepEqual(events, [{reason:'secret_detected'}], 'private observe skips are not published');
    assert.ok(!JSON.stringify([d.receipt, observed.receipt, tf.stats()]).includes(canary));
  } finally {
    diagnostics.unsubscribe(listener);
    tf.close();
    rmSync(store, {recursive:true, force:true});
  }
});

test('standalone SDK publishes just its one visible skip code', async () => {
  const old = process.env.TOKENFOLD_SDK_OFF;
  const events = [];
  const diagnostics = channel('tokenfold:sdk:skip');
  const listener = event => events.push(event);
  diagnostics.subscribe(listener);
  try {
    process.env.TOKENFOLD_SDK_OFF = '1';
    const source = 'must not enter the SDK diagnostic';
    const d = await prepare(source);
    assert.deepEqual([d.output, d.reason], [source, 'env_off']);
    assert.deepEqual(events, [{reason:'env_off'}]);
    assert.ok(Object.isFrozen(events[0]));
  } finally {
    diagnostics.unsubscribe(listener);
    if (old === undefined) delete process.env.TOKENFOLD_SDK_OFF;
    else process.env.TOKENFOLD_SDK_OFF = old;
  }
});

test('SDK skip diagnostics ignore inherited receipt accessors', async t => {
  const proto = native()._SdkClient.prototype;
  const prepareJson = proto.prepareJson;
  const diagnostics = channel('tokenfold:sdk:skip');
  const old = process.env.TOKENFOLD_SDK_OFF;
  try {
    process.env.TOKENFOLD_SDK_OFF = '1';
    for (const [name, receiptFields, fabricated] of [
      ['bypass', {}, undefined],
      ['units', {}, [{skip_reason:'secret_detected'}]],
      ['reason', {bypass:{source:'sdk'}}, 'secret_detected'],
      ['skip_reason', {units:[{path:'/unrelated'}]}, 'secret_detected'],
    ]) {
      await t.test(name, async () => {
        const events = [];
        const listener = event => events.push(event);
        const previous = Object.getOwnPropertyDescriptor(Object.prototype, name);
        let gets = 0;
        proto.prepareJson = async function (...args) {
          const reply = JSON.parse(await prepareJson.apply(this, args));
          delete reply.receipt.bypass;
          delete reply.receipt.units;
          return JSON.stringify({ ...reply, receipt: { ...reply.receipt, ...receiptFields } });
        };
        diagnostics.subscribe(listener);
        Object.defineProperty(Object.prototype, name, { configurable: true, get() {
          gets++;
          if (fabricated === undefined) throw new Error('inherited receipt accessor');
          return fabricated;
        } });
        let result;
        try { result = await prepare('keep original'); }
        finally {
          if (previous) Object.defineProperty(Object.prototype, name, previous);
          else delete Object.prototype[name];
          proto.prepareJson = prepareJson;
          diagnostics.unsubscribe(listener);
        }
        assert.equal(result.output, 'keep original');
        assert.deepEqual(events, [{reason:'env_off'}]);
        assert.equal(gets, 0);
      });
    }
  } finally {
    if (old === undefined) delete process.env.TOKENFOLD_SDK_OFF;
    else process.env.TOKENFOLD_SDK_OFF = old;
  }
});

test('default provider preparation ignores a broken configured model registry', () => {
  const config = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-model-isolation-'));
  const script = `
import assert from 'node:assert/strict';
const { Tokenfold } = await import(process.argv[1]);
const tf = new Tokenfold();
const body = {model:'gpt-4o', messages:[{role:'user', content:'offline fixture'}]};
const known = {protocol:'openai_chat', targetTokens:100, requireTarget:true};
for (const policy of [undefined, {deadlineMs:2000}]) {
  const q = await tf.prepareRequest(body, {...known, ...(policy && {policy})});
  assert.equal(q.output, body);
  assert.equal(q.exact, true);
  assert.equal(q.budget_status, 'met');
}
await assert.rejects(tf.prepare('fixture',{model:'gpt-4o'}), {code:'bad_option'});
tf.close();`;
  try {
    writeFileSync(join(config, 'models.toml'), 'fixture_invalid = [');
    execFileSync(process.execPath, ['--input-type=module', '-e', script, new URL('../dist/index.js', import.meta.url).href],
      { cwd:config, env:{...process.env, TOKENFOLD_CONFIG_DIR:config, TOKENFOLD_SDK_OFF:'0'}, timeout:20_000 });
    assert.deepEqual(readdirSync(config), ['models.toml']);
  } finally { rmSync(config, { recursive:true, force:true }); }
});

test('the SDK accepts detector format labels without guessing a protocol', async () => {
  assert.equal((await prepare('fixture log', {format:'build_log'})).kind, 'build_log');
  const code = 'fn main() { println!("fixture"); }';
  assert.equal((await prepare(code, {format:'code:rust'})).output, code);
  const source = '{ "messages" : [ { "role" : "user", "content" : "hi" } ] }';
  const data = await prepare(source, {format:'json_messages'});
  assert.equal(data.kind, 'json_messages');
  assert.deepEqual(JSON.parse(data.output), JSON.parse(source));
  assert.equal(data.receipt.format, 'json');
  await assert.rejects(prepare('not JSON', {format:'json_messages'}), {code:'not_json'});
  await assert.rejects(prepare('private fixture', {format:'code:not-a-label'}), {code:'bad_option'});
});

test('provider output reserve uses the wire model even with a tokenizer override', async () => {
  const body = {model:'gpt-4o', messages:[{role:'user', content:'keep the whole request'}]};
  const tf = new Tokenfold();
  try {
    const known = {protocol:'openai_chat', model:'gpt-4.1', policy:{reserveOutputTokens:127_999}};
    const soft = await tf.prepareRequest(body, known);
    assert.equal(soft.budget_status, 'unmet');
    assert.equal(soft.receipt.budget.target_tokens, 1);
    assert.equal(soft.output, body);
    await assert.rejects(tf.prepareRequest(body, {...known, targetTokens:200, requireTarget:true}),
      error => error.code === 'unmet' && error.receipt.budget.target_tokens === 1);
    const tooLarge = await tf.prepareRequest(body, {...known, policy:{reserveOutputTokens:128_000}});
    assert.equal(tooLarge.receipt.budget.target_tokens, 0);
    assert.equal(tooLarge.reason, 'output_reserve_exhausted');
    assert.equal(tooLarge.output, body);
    const missing = {...body, model:'not-in-local-registry'};
    const noBudget = await tf.prepareRequest(missing, known);
    assert.equal(noBudget.budget_status, 'unknown');
    assert.equal(noBudget.output, missing);
  } finally { tf.close(); }
});

test('provider role policy and size thresholds are explicit and scoped', async () => {
  const value = { items: Array.from({length: 12}, (_, id) => ({id, status:'ready'})) };
  const source = JSON.stringify(value, null, 2);
  const roles = ['system', 'user', 'assistant', 'user'];
  const body = {model:'gpt-4o', messages:roles.map(role => ({role, content:source}))};
  const tf = new Tokenfold({policy:{compressSystem:true, compressUserMessages:true}});
  try {
    assert.equal((await tf.prepare(source)).kind, 'json');
    await assert.rejects(tf.prepare(source, {policy:{compressSystem:false}}), {code:'bad_option'});
    const result = await tf.prepareRequest(body, {protocol:'openai_chat', policy:{frozenPrefixMessages:1}});
    assert.equal(result.changed, true, result.reason);
    assert.deepEqual(result.output.messages.map(m => m.role), roles);
    assert.deepEqual(result.output.messages.map(m => m.content !== source), [false, true, false, false]);
    assert.deepEqual(JSON.parse(result.output.messages[1].content), value);
    assert.equal(body.messages[1].content, source);
    const guarded = await tf.prepareRequest(body, {protocol:'openai_chat', policy:{minUnitTokens:100_000}});
    assert.equal(guarded.output, body);
  } finally { tf.close(); }
});

test('protectRecentTurns keeps tool rows lossless and is provider-only', async () => {
  const rows = { rows: Array.from({length: 20}, (_, id) => ({id, data: 'ordinary queue telemetry '.repeat(12)})) };
  const content = JSON.stringify(rows, null, 2);
  const body = {model:'gpt-4o', messages:[{role:'user', content:'Run the queue check.'},
    {role:'assistant', tool_calls:[{type:'function', id:'check', function:{name:'queue', arguments:'{}'}}]},
    {role:'tool', tool_call_id:'check', content}]};
  const tf = new Tokenfold();
  try {
    const {output} = await tf.prepareRequest(body, {protocol:'openai_chat', fidelity:'lossy',
      allowUnrecoverable:true, policy:{keepRatio:0.4, protectRecentTurns:1}});
    assert.deepEqual(JSON.parse(output.messages[2].content), rows);
    assert.ok(output.messages[2].content.length < content.length);
    await assert.rejects(tf.prepare(content, {policy:{protectRecentTurns:1}}), {code:'bad_option'});
  } finally { tf.close(); }
});

test('fromConfig discovers project config without granting storage authority', () => {
  const dir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-config-'));
  const module = new URL('../dist/index.js', import.meta.url).href;
  const child = `
import assert from 'node:assert/strict';
import {writeFileSync} from 'node:fs';
const { Tokenfold } = await import(process.argv[1]);
const source = '{ "items" : [ 1, 2, 3, 4, 5 ] }';
const plain = new Tokenfold();
assert.equal((await plain.prepare(source, {format:'json'})).changed, true);
plain.close();
const configured = Tokenfold.fromConfig();
assert.equal((await configured.prepare(source)).kind, 'text');
await assert.rejects(configured.prepare(source, {requireTarget:true, model:'gpt-4o'}), {name:'BudgetError'});
const d = await configured.prepare(source, {format:'json', disable:[], compressors:['json_minify'],
    targetTokens:100, requireTarget:true, model:'gpt-4o'});
assert.equal(d.output, source);
configured.close();
assert.throws(() => Tokenfold.fromConfig(null, {fidelity:'reversible'}), {code:'needs_store'});
const overridden = Tokenfold.fromConfig(null, {targetTokens:100});
assert.equal((await overridden.prepare(source, {requireTarget:true, model:'gpt-4o'})).output, source);
overridden.close();
writeFileSync('.tokenfoldrc', '[policy]\\ncompress_system = true\\nreserve_output_tokens = 127999\\n');
const body = { model:'gpt-4o', messages:[{role:'system', content:source},{role:'user', content:source}] };
const discovered = Tokenfold.fromConfig();
const ignored = await discovered.prepareRequest(body, {protocol:'openai_chat'});
assert.equal(ignored.output, body);
assert.equal(ignored.budget_status, null);
discovered.close();
const trusted = Tokenfold.fromConfig('.tokenfoldrc');
const edited = await trusted.prepareRequest(body, {protocol:'openai_chat'});
assert.equal(edited.receipt.budget.target_tokens, 1);
assert.equal(edited.output.messages[0].content, '{"items":[1,2,3,4,5]}');
assert.equal(edited.output.messages[1].content, source);
trusted.close();
`;
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('TOKENFOLD_')));
  env.TOKENFOLD_CONFIG_DIR = join(dir, 'empty-global');
  try {
    writeFileSync(join(dir, '.tokenfoldrc'), '[compression]\ntarget_tokens = 1\nformat = "text"\ncompressors = []\n[retrieval]\nstore_originals = true\n');
    execFileSync(process.execPath, ['--input-type=module', '-e', child, module], { cwd: dir, env });
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('three-turn cache replay survives two clients, overlapping conversations and restart', async () => {
  function append(body, label, turn, targeted) {
    const id = `${label}-${turn}`;
    const rows = targeted
      ? Array.from({ length: 18 }, (_, i) => ({ id: i, detail: `${id} fixture detail `.repeat(32) }))
      : [id, 2, 3, 4, 5];
    return { ...body, messages: [...body.messages,
      { role: 'assistant', tool_calls: [{ id, type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
      { role: 'tool', tool_call_id: id, content: JSON.stringify({ rows }, null, 1) },
    ] };
  }
  async function conversation(label, targeted, clients) {
    let history = { model: 'gpt-4o', messages: [{ role: 'user', content: label }] };
    if (targeted) history.tools = [clients[0].retrieveTool('openai_chat')];
    let originals = history, request;
    for (let turn = 0; turn < 3; turn++) {
      const client = clients[turn % 2];
      request = append(history, label, turn, targeted);
      if (!targeted) originals = append(originals, label, turn, targeted);
      const d = await client.prepareRequest(request, { protocol: 'openai_chat' });
      assert.equal(d.changed, true, d.reason);
      assert.equal(JSON.stringify(d.output.messages.slice(0, -2)), JSON.stringify(history.messages));
      assert.notEqual(d.output.messages.at(-1).content, request.messages.at(-1).content);
      if (targeted) assert.ok(d.output.messages.at(-1).content.includes('$tf_ref'));
      const fixed = await client.prepareRequest(d.output, { protocol: 'openai_chat' });
      assert.equal(fixed.changed, false);
      assert.equal(fixed.output, d.output);
      history = d.output;
    }
    return [targeted ? request : originals, history];
  }
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-replay-'));
  try {
    const checks = [];
    for (const targeted of [false, true]) {
      const config = targeted ? { store: true, dataDir, fidelity: 'reversible', targetTokens: 1 } : {};
      const left = new Tokenfold(config), right = new Tokenfold(config);
      try {
        checks.push([config, await Promise.all([
          conversation('left', targeted, [left, right]), conversation('right', targeted, [right, left]),
        ])]);
      } finally { left.close(); right.close(); }
    }
    const child = `
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
const { Tokenfold } = await import(process.argv[1]);
for (const [config, pairs] of JSON.parse(readFileSync(0, 'utf8'))) {
  const client = new Tokenfold(config);
  for (const [request, expected] of pairs) {
    const d = await client.prepareRequest(request, { protocol: 'openai_chat' });
    assert.equal(d.changed, true);
    assert.equal(JSON.stringify(d.output), JSON.stringify(expected));
    const fixed = await client.prepareRequest(d.output, { protocol: 'openai_chat' });
    assert.equal(fixed.changed, false);
    assert.equal(fixed.output, d.output);
  }
  client.close();
}`;
    execFileSync(process.execPath, ['--input-type=module', '-e', child, new URL('../dist/sdk.js', import.meta.url).href],
      { input: JSON.stringify(checks), env: { ...process.env, TOKENFOLD_SDK_OFF: '0' }, timeout: 20000 });
  } finally { rmSync(dataDir, { recursive: true, force: true }); }
});

test('staged root has one stateless default in a fresh process', () => {
  const cwd = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-root-'));
  try {
    const script = `
import assert from 'node:assert/strict';
const { prepare, restore, stats } = await import(process.argv[1]);
const replies = await Promise.all([prepare('first'), prepare('second')]);
assert.deepEqual(replies.map(d => d.output), ['first', 'second']);
assert.equal(await restore('ordinary text'), 'ordinary text');
assert.equal(stats().calls, 2);
assert.equal(stats().unwrapped_calls, 0);
assert.deepEqual(stats().retrieval, { hit: 0, miss: 0, expired: 0 });`;
    execFileSync(process.execPath, ['--input-type=module', '-e', script, new URL('../dist/sdk.js', import.meta.url).href],
      { cwd, timeout: 20000, env: { ...process.env, TOKENFOLD_DATA_DIR: join(cwd, 'data'),
        TOKENFOLD_CONFIG_DIR: join(cwd, 'config'), TOKENFOLD_SDK_OFF: '0' } });
    assert.deepEqual(readdirSync(cwd), []);
  } finally { rmSync(cwd, { recursive: true, force: true }); }
});

test('irreversible preparation requires consent and never publishes row originals', async () => {
  const rows = Array.from({ length: 20 }, (_, id) => ({ id, note: 'fixture detail, '.repeat(45) }));
  const data = { rows };
  const args = { fidelity: 'lossy', policy: { keepRatio: 0.2 } };
  const bad = error => error instanceof InputError && error.code === 'bad_option';
  await assert.rejects(prepare(data, args), bad);
  assert.throws(() => new Tokenfold({ allowUnrecoverable: true }), bad);
  const options = { ...args, allowUnrecoverable: true };
  const decision = await prepare(data, options);
  const check = text => {
    const kept = JSON.parse(text).rows;
    assert.ok(kept.length > 0 && kept.length < rows.length);
    for (const row of kept) assert.deepEqual(row, rows[row.id]);
    assert.ok(!text.includes('$tf_ref'));
  };
  check(decision.output);
  assert.equal(decision.receipt.fidelity, 'lossy');
  assert.equal(decision.receipt.quality.gate_passed, false);
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-irreversible-'));
  const tf = new Tokenfold({ store: true, dataDir, ...options });
  try {
    await assert.rejects(tf.prepare(data, { allowUnrecoverable: false }), bad);
    const request = { model: 'gpt-4o', messages: [
      { role: 'user', content: 'protected prefix' },
      { role: 'assistant', tool_calls: [{ id: 'one', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
      { role: 'tool', tool_call_id: 'one', content: JSON.stringify(data) },
    ] };
    const prepared = await tf.prepareRequest(request, { protocol: 'openai_chat' });
    check(prepared.output.messages[2].content);
    assert.deepEqual(prepared.output.messages.slice(0, 2), request.messages.slice(0, 2));
    assert.equal(prepared.output.messages[2].tool_call_id, 'one');
    assert.equal(prepared.output.tools, undefined);
    assert.equal(prepared.receipt.fidelity, 'lossy');
    assert.equal(prepared.receipt.quality.gate_passed, false);
    assert.equal(prepared.receipt.units[0].fidelity, 'lossy');
    assert.equal(prepared.receipt.units[0].lossless_proof, undefined);
    const frozen = await tf.prepareRequest(request, {
      protocol: 'openai_chat', policy: { frozenPrefixMessages: request.messages.length },
    });
    assert.equal(frozen.output, request);
    assert.equal(frozen.receipt.quality, null);
    const guarded = await tf.prepareRequest(request, {
      protocol: 'openai_chat', preservePatterns: ['fixture detail'],
    });
    assert.equal(guarded.output, request);
    assert.equal(guarded.receipt.quality, null);
    assert.ok(guarded.receipt.warnings.some(w => w.message.includes('protected row')));
    const observed = await tf.prepareRequest(request, { protocol: 'openai_chat', mode: 'observe' });
    assert.equal(observed.output, request);
    assert.ok(observed.would_save > 0);
    await assert.rejects(tf.prepareRequest(request, { protocol: 'openai_chat', targetTokens: 1, requireTarget: true }),
      error => error instanceof sdk.BudgetError && error.code === 'unmet');
    assert.ok(!readdirSync(dataDir, { recursive: true }).some(path => path.endsWith('.bin')));
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('named local accounting cannot certify a different provider model', async () => {
  const text = '中文测试こんにちは👋🏽';
  const tf = new Tokenfold({ model: 'claude-sonnet-4-6' });
  try {
    const approx = await tf.prepare(text);
    assert.deepEqual([approx.exact, approx.tokens_after], [false, 7]);
    await assert.rejects(tf.prepare(text, { targetTokens: 9, requireTarget: true }),
      error => error instanceof sdk.BudgetError && error.code === 'unknown' && !error.receipt.estimator.is_exact);
    const exact = await tf.prepare(text, { model: 'gpt-4o', targetTokens: 9, requireTarget: true });
    assert.deepEqual([exact.exact, exact.tokens_after, exact.budget_status], [true, 7, 'met']);
    assert.notEqual(exact.receipt.feature_digest, approx.receipt.feature_digest);
    const body = { model: 'gpt-4o', messages: [] };
    const mismatch = await tf.prepareRequest(body, { protocol: 'openai_chat' });
    assert.equal(mismatch.output, body);
    assert.equal(mismatch.exact, false);
    assert.equal((await tf.prepareRequest(body, { protocol: 'openai_chat', model: null })).exact, true);
    await assert.rejects(tf.prepare(text, { model: 'unregistered-local-model' }),
      error => error instanceof InputError && error.code === 'bad_option' && !error.message.includes('unregistered-local-model'));
  } finally { tf.close(); }
});

test('named alternate tokenizer keeps cold unknown accounting and exact warm counts', () => {
  const config = fileURLToPath(new URL('../../../tests/fixtures/sdk-prepare/named-models', import.meta.url));
  const script = `
import assert from 'node:assert/strict';
const { Tokenfold, BudgetError } = await import(process.argv[1]);
const text = ${JSON.stringify('中文测试こんにちは👋🏽')};
const tf = new Tokenfold({ model: 'test-local-cl100k' });
assert.equal((await tf.prepare(text, { model:null, format:'text' })).tokens_after, 7);
const cold = await tf.prepare(text, {format:'text', policy:{deadlineMs:1}});
assert.deepEqual([cold.output, cold.reason, cold.tokens_after, cold.exact], [text,'deadline',null,false]);
const warm = await tf.prepare(text, {format:'text',policy:{deadlineMs:0}});
assert.deepEqual([warm.tokens_after,warm.receipt.estimator.model,warm.exact],[10,'cl100k_base',true]);
await assert.rejects(tf.prepare(text, {format:'text',targetTokens:8,requireTarget:true}),
  error => error instanceof BudgetError && error.code === 'unmet' && error.receipt.estimator.model === 'cl100k_base');
const unpinned = await tf.prepare(text, {format:'text',model:null,targetTokens:8,requireTarget:true});
assert.deepEqual([unpinned.tokens_after,unpinned.budget_status],[7,'met']);
const body = {model:'gpt-4o', messages:[{role:'user', content:text}]};
const estimated = await tf.prepareRequest(body,{protocol:'openai_chat',mode:'passthrough'});
assert.equal(estimated.output,body);
assert.deepEqual([estimated.exact,estimated.receipt.estimator.model],[false,'cl100k_base']);
const aligned = await tf.prepareRequest({...body,model:'test-local-cl100k'},{protocol:'openai_chat'});
assert.deepEqual([aligned.exact,aligned.receipt.estimator.model],[true,'cl100k_base']);
tf.close();`;
  execFileSync(process.execPath, ['--input-type=module', '-e', script, new URL('../dist/sdk.js', import.meta.url).href],
    { env: { ...process.env, TOKENFOLD_CONFIG_DIR: config, TOKENFOLD_SDK_OFF: '0' }, timeout: 20000 });
});

test('preserve patterns protect decoded tool arrays and warn before publishing originals', async () => {
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-preserve-row-'));
  const rows = Array.from({ length: 14 }, (_, id) => ({ id, note: 'fixture detail, '.repeat(55) }));
  rows[9].note += '\ninline-only-tag';
  const sibling = Array.from({ length: 14 }, (_, id) => ({ id, note: 'independent detail, '.repeat(55) }));
  const data = { guarded: rows, other: sibling };
  const pattern = '(?m)^inline-only-tag$';
  const tf = new Tokenfold({ store: true, dataDir, preservePatterns: [pattern] });
  const args = { fidelity: 'reversible', policy: { keepRatio: 0.12 } };
  try {
    const body = { model: 'gpt-4o', tools: [tf.retrieveTool('openai_chat')], messages: [
      { role: 'assistant', tool_calls: [{ id: 'call-1', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
      { role: 'tool', tool_call_id: 'call-1', content: JSON.stringify(data) },
    ] };
    const result = await tf.prepareRequest(body, { protocol: 'openai_chat', ...args });
    const text = result.output.messages[1].content;
    assert.deepEqual(JSON.parse(text).guarded, rows);
    assert.ok(JSON.parse(text).other.some(row => '$tf_ref' in row));
    assert.deepEqual(JSON.parse(await tf.restore(text)), data);
    assert.ok(result.receipt.warnings.some(w => w.code === 'safety_downgrade' && w.message.includes('protected row')));
    assert.ok(!JSON.stringify(result.receipt).includes(pattern));
    const files = readdirSync(dataDir, { recursive: true }).filter(path => path.endsWith('.bin'));
    assert.ok(files.length > 0);
    for (const path of files) assert.ok(sibling.some(row => JSON.stringify(row) === readFileSync(join(dataDir, path), 'utf8')));
    const control = await tf.prepare(data, { ...args, preservePatterns: [] });
    assert.ok('$tf_ref' in JSON.parse(control.output).guarded[9]);
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
  await assert.rejects(prepare('text', { preservePatterns: ['[fixture-private'] }),
    error => error instanceof InputError && error.code === 'bad_option' && !error.message.includes('fixture-private'));
});

test('prepare query prioritizes relevant decoded rows and keeps exact recoverability', async () => {
  const rows = Array.from({ length: 24 }, (_, id) => ({ id, note: 'ordinary fixture content, '.repeat(32) }));
  rows[8].note += '\nORCHARD';
  rows[15].note += '\nHARBOR';
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-query-'));
  const tf = new Tokenfold({ store: true, dataDir, query: 'orchard, nonce341' });
  try {
    const outputs = [], digests = [];
    for (const [options, index] of [[{}, 8], [{query: 'harbor'}, 15]]) {
      const d = await tf.prepare(rows, { ...options, fidelity: 'reversible', policy: { keepRatio: 0.22 } });
      assert.equal(d.changed, true);
      assert.deepEqual(JSON.parse(d.output)[index], rows[index]);
      assert.deepEqual(JSON.parse(await tf.restore(d.output, { query: null })), rows);
      assert.ok(!JSON.stringify(d.receipt).includes('nonce341'));
      outputs.push(d.output);
      digests.push(d.receipt.feature_digest);
    }
    assert.notEqual(...outputs);
    assert.equal(...digests);
  } finally { tf.close(); rmSync(dataDir, { recursive: true, force: true }); }
});

test('query defaults apply to data and restore, not provider preparation', async () => {
  const tf = new Tokenfold({ query: 'orchard' });
  try {
    assert.equal((await tf.prepare('plain text')).output, 'plain text');
    assert.equal(await tf.restore('The ORCHARD is here'), 'The ORCHARD is here');
    await assert.rejects(tf.restore('Dock only'), { name: 'MissingError', code: 'not_found' });
    assert.equal(await tf.restore('Dock only', { query: 'dock' }), 'Dock only');
    assert.equal(await tf.restore('Dock only', { query: null }), 'Dock only');
    const body = { model: 'gpt-4o', messages: [] };
    assert.equal((await tf.prepareRequest(body, { protocol: 'openai_chat' })).output, body);
    await assert.rejects(tf.prepareRequest(body, { protocol: 'openai_chat', query: 'not applicable' }),
      { name: 'InputError', code: 'bad_option' });
  } finally { tf.close(); }
  await assert.rejects(prepare('text', { query: '?!' }), { name: 'InputError', code: 'bad_option' });
});

test('custom async counter accounts for exact original and candidate payloads', async () => {
  const seen = [];
  const counter = Object.assign(async action => {
    assert.ok(Object.isFrozen(action));
    seen.push(action);
    return [action.purpose === 'original' ? 12 : 4, 'exact'];
  }, { id: 'fixture-counter' });
  const text = '{ "items" : [ 1, 2, 3 ] }';
  const body = { model: 'gpt-4o', messages: [
    { role: 'assistant', tool_calls: [{ id: 'call-1', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
    { role: 'tool', tool_call_id: 'call-1', content: text },
  ] };
  const tf = new Tokenfold({ counter, targetTokens: 5, requireTarget: true });
  try {
    const a = await tf.prepare(text);
    const b = await tf.prepareRequest(body, { protocol: 'openai_chat' });
    assert.equal(a.output, '{"items":[1,2,3]}');
    assert.equal(b.output.messages[1].content, a.output);
    assert.equal(b.output.messages[0], body.messages[0]);
    assert.deepEqual(seen.map(({scope, purpose}) => [scope, purpose]), [
      ['rendered_text', 'original'], ['rendered_text', 'candidate'],
      ['provider_request', 'original'], ['provider_request', 'candidate'],
    ]);
    assert.deepEqual(JSON.parse(seen[2].payload), body);
    assert.deepEqual(JSON.parse(seen[3].payload), b.output);
    for (const d of [a, b]) {
      assert.deepEqual([d.tokens_before, d.tokens_after, d.saved, d.budget_status], [12, 4, 8, 'met']);
      assert.equal(d.receipt.sdk_accounting.counter_id, 'fixture-counter');
    }
    await tf.prepare('builtin', { counter: null, targetTokens: 100 });
    assert.equal(seen.length, 4);
  } finally { tf.close(); }
});

test('custom counter errors, invalid counts and estimates cannot prove a hard target', async () => {
  const tf = new Tokenfold();
  try {
    for (const counter of [async () => { throw Error('private hook exception'); },
      () => [1, 'estimated'], () => [true, 'exact']]) {
      await assert.rejects(tf.prepare('plain text', { counter, targetTokens: 1, requireTarget: true }),
        error => error instanceof sdk.BudgetError && error.code === 'unknown' &&
          !!error.receipt && !error.message.includes('private hook exception'));
    }
    assert.equal(tf.stats().hook_errors, 2);
  } finally { tf.close(); }
});

test('abort while a custom counter awaits prevents another callback and a decision', { timeout: 7000 }, async () => {
  const abort = new AbortController();
  const reason = { label: 'cancel during counter' };
  const { promise: began, resolve: admitted } = Promise.withResolvers();
  const { promise: blocked, resolve: release } = Promise.withResolvers();
  let calls = 0;
  const receipts = [];
  const tf = new Tokenfold({ onReceipt: receipt => receipts.push(receipt) });
  try {
    const pending = tf.prepare('{ "items" : [ 1, 2, 3 ] }', { signal: abort.signal, async counter() {
      calls++;
      admitted();
      return blocked;
    } });
    const rejected = assert.rejects(pending, value => value === reason);
    await Promise.race([began, rejected]);
    abort.abort(reason);
    await rejected;
    release([12, 'exact']);
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(calls, 1);
    assert.deepEqual(receipts, []);
    assert.equal(tf.stats().calls, 0);
  } finally { release([12, 'exact']); tf.close(); }
});

test('stepped reversible finish cannot publish originals after a winning abort', { timeout: 7000 }, async () => {
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-custom-counter-abort-'));
  const tf = new Tokenfold({ store: true, dataDir });
  const abort = new AbortController();
  const reason = new Error('fixture aborted before publication');
  const { promise: parked, resolve: reachedFinish } = Promise.withResolvers();
  const { promise: gate, resolve: releaseFinish } = Promise.withResolvers();
  const proto = native()._SdkClient.prototype;
  const original = proto.beginPrepare;
  let finishing;
  proto.beginPrepare = async function (...args) {
    const real = await original.apply(this, args);
    return {
      action: () => real.action(), step: wire => real.step(wire),
      finish: token => {
        finishing = gate.then(() => real.finish(token));
        reachedFinish();
        return finishing;
      },
    };
  };
  try {
    const rows = Array.from({ length: 28 }, (_, id) => ({ id, note: 'bounded fixture words, '.repeat(28) }));
    const patterns = [];
    const pending = tf.prepare(rows, { fidelity: 'reversible', policy: { keepRatio: 0.35, deadlineMs: 5000 },
      signal: abort.signal, counter(action) {
        patterns.push(action.payload.includes('$tf_ref'));
        return [action.purpose === 'original' ? 1000 : 40, 'exact'];
      } });
    const rejected = assert.rejects(pending, value => value === reason);
    await Promise.race([parked, rejected]);
    assert.deepEqual(patterns, [false, true]);
    abort.abort(reason);
    await rejected;
    releaseFinish();
    assert.equal(JSON.parse(await finishing).error.code, 'cancelled');
    assert.ok(!readdirSync(dataDir, { recursive: true }).some(name => name.endsWith('.bin')));
    assert.equal(tf.stats().calls, 0);
  } finally {
    releaseFinish();
    proto.beginPrepare = original;
    tf.close();
    await finishing?.catch(() => {});
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('a counter failure does not change stats when its native decision is cancelled', { timeout: 7000 }, async () => {
  const tf = new Tokenfold();
  const abort = new AbortController();
  const reason = { label: 'discard the pending decision' };
  const { promise: parked, resolve: reachedFinish } = Promise.withResolvers();
  const { promise: gate, resolve: releaseFinish } = Promise.withResolvers();
  const proto = native()._SdkClient.prototype;
  const original = proto.beginPrepare;
  let finishing;
  proto.beginPrepare = async function (...args) {
    const real = await original.apply(this, args);
    return {
      action: () => real.action(), step: wire => real.step(wire),
      finish: token => {
        finishing = gate.then(() => real.finish(token));
        reachedFinish();
        return finishing;
      },
    };
  };
  try {
    const pending = tf.prepare('text', { signal: abort.signal, counter() { throw Error('private failure'); } });
    const rejected = assert.rejects(pending, value => value === reason);
    await Promise.race([parked, rejected]);
    abort.abort(reason);
    await rejected;
    releaseFinish();
    assert.equal(JSON.parse(await finishing).error.code, 'cancelled');
    assert.deepEqual([tf.stats().calls, tf.stats().hook_errors], [0, 0]);
  } finally {
    releaseFinish();
    proto.beginPrepare = original;
    tf.close();
    await finishing?.catch(() => {});
  }
});

test('typed facade distinguishes text, data, and explicit requests', async () => {
  assert.equal(root.prepare, prepare);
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

test('typed JSON uses the shared number baseline and restores text digits', async () => {
  const fixture = JSON.parse(readFileSync(new URL('../../../tests/fixtures/sdk-fit/numbers.json', import.meta.url)));
  const expected = fixture.canonical_json;
  const expectedTokens = (await prepare(expected, { mode: 'passthrough' })).tokens_before;
  assert.notEqual(expectedTokens, null);
  for (const value of fixture.equivalent_inputs) {
    for (const mode of ['optimize', 'observe', 'passthrough']) {
      const decision = await prepare(value, { mode });
      assert.deepEqual([decision.output, decision.tokens_before], [expected, expectedTokens]);
      // JSON numbers have one zero in the shared typed snapshot; JS identity distinguishes -0.
      assert.deepEqual(JSON.parse(await sdk.restore(decision.output)), JSON.parse(JSON.stringify(value)));
    }
  }
  const digits = ['100000000000000001', '100000000000000002', '18446744073709551615', '-9223372036854775808'];
  const text = `[${digits.map(n => `{"long_record_identifier":${n},"long_record_current_state":"ready"}`).join(',')}]`;
  assert.equal(await sdk.restore((await prepare(text, { representation: 'json' })).output), text);
  const folded = await prepare(text, { representation: 'folded' });
  assert.equal(folded.changed, true);
  assert.equal(await sdk.restore(folded.output), text);
});

test('direct provider preparation rejects Proxy and subclass hooks before serialization', async t => {
  const tf = new Tokenfold();
  const options = { protocol: 'openai_chat', policy: { deadlineMs: 0 } };
  const body = { model: 'gpt-4o', messages: [] };
  try {
    await t.test('root and nested objects cannot invoke Proxy traps', async () => {
      const seen = [];
      const protectedObject = value => new Proxy(value, {
        getPrototypeOf() {
          seen.push('prototype lookup');
          throw new Error('private prototype trap');
        },
        ownKeys() {
          seen.push('key enumeration');
          throw new Error('private key trap');
        },
      });
      for (const request of [protectedObject(body), { ...body, metadata: protectedObject({}) }]) {
        await assert.rejects(tf.prepareRequest(request, options), { name: 'InputError', code: 'not_json' });
      }
      assert.deepEqual(seen, []);
    });

    await t.test('an array subclass cannot run inherited toJSON', async () => {
      const seen = [];
      class Messages extends Array {
        toJSON() {
          seen.push('custom JSON');
          throw new Error('private serialization hook');
        }
      }
      await assert.rejects(tf.prepareRequest({ ...body, messages: new Messages() }, options),
        { name: 'InputError', code: 'not_json' });
      assert.deepEqual(seen, []);
    });

    await t.test('ordinary arrays and null-prototype records remain supported', async () => {
      const request = Object.assign(Object.create(null), { ...body, metadata: { valid: [1, null] } });
      assert.equal((await tf.prepareRequest(request, options)).output, request);
    });
  } finally { tf.close(); }
});

test('JSON admission does not run inherited toJSON hooks', async t => {
  const script = `
    import assert from 'node:assert/strict';
    const { json } = await import(process.argv[1]);
    const array = process.argv[2] === 'array getter';
    const prototype = array ? Array.prototype : Object.prototype;
    const saved = Object.getOwnPropertyDescriptor(prototype, 'toJSON');
    const body = { messages: [] };
    let calls = 0;
    let refused;
    try {
      const hook = array
        ? { get() { calls++; return () => null; } }
        : { value() { calls++; return null; } };
      Object.defineProperty(prototype, 'toJSON', { ...hook, configurable: true });
      try { json(body); } catch (error) { refused = error; }
    } finally {
      if (saved) Object.defineProperty(prototype, 'toJSON', saved);
      else delete prototype.toJSON;
    }
    assert.equal(calls, 0, 'no inherited serializer code may run');
    assert.match(refused?.message ?? '', /invalid JSON input/);
    assert.equal(json({ toJSON: 42, messages: [] }), '{"toJSON":42,"messages":[]}');
  `;
  for (const fixture of ['array getter', 'record method']) {
    await t.test(fixture, () =>
      execFileSync(process.execPath, ['--input-type=module', '-e', script,
        new URL('../dist/types.js', import.meta.url).href, fixture]));
  }
});

test('typed JSON error reports a position without user keys, values or traps', async () => {
  for (const [bad, label] of [[NaN, 'non-finite number'], [Infinity, 'non-finite number'],
    [2 ** 53, 'unsafe integer'], [999n, 'bigint'], ['\ud800', 'invalid Unicode string']]) {
    await assert.rejects(prepare({ good: 0, 'private key': [false, bad] }), err =>
      err instanceof InputError && err.code === 'not_json' && err.message.includes(label) &&
      err.message.includes('$[member 1][1]') && !err.message.includes('private'));
  }
  let touched = false;
  const trapped = new Proxy({}, { ownKeys() { touched = true; throw new Error('private trap'); } });
  await assert.rejects(prepare(trapped), { name: 'InputError', code: 'not_json', message: 'unsupported object at $' });
  class TypedItems extends Array {
    toJSON() { touched = true; return ['private value']; }
  }
  await assert.rejects(prepare(new TypedItems(1, 2)), { name: 'InputError', code: 'not_json', message: 'unsupported object at $' });
  assert.equal(touched, false);
});

test('raw out-of-range integers keep the original representation', async () => {
  for (const number of ['18446744073709551616', '-9223372036854775809', '9'.repeat(400)]) {
    const text = `{ "value" : ${number}, "valid" : [ 1, 2 ] }`;
    for (const representation of ['json', 'folded']) {
      const decision = await prepare(text, { representation });
      assert.deepEqual([decision.output, decision.changed, decision.reason], [text, false, 'unsafe_number']);
      assert.equal(decision.receipt.bypass.reason, 'unsafe_number');
    }
  }
});

test('receipt hooks are immutable, receive unique IDs and cannot change decisions', async () => {
  const seen = [];
  const tf = new Tokenfold({ onReceipt: receipt => {
    seen.push(receipt);
    receipt.estimator.backend = 'should not write';
  } });
  try {
    const d = await tf.prepare('hello', { mode: 'passthrough' });
    assert.equal(d.output, 'hello');
    assert.equal(d.receipt.request_id, seen[0].request_id);
    assert.ok(d.receipt.request_id);
    assert.ok(Object.isFrozen(seen[0].estimator));
    assert.notEqual(d.receipt.estimator.backend, 'should not write');
    await assert.rejects(tf.prepare('keep enough words '.repeat(20), { targetTokens: 1, requireTarget: true }),
      error => error instanceof sdk.BudgetError && error.receipt.request_id === seen[1].request_id);
    assert.notEqual(seen[0].request_id, seen[1].request_id);
    await tf.prepare('suppressed', { onReceipt: null });
    assert.equal(seen.length, 2);
    assert.equal(tf.stats().hook_errors, 2);
  } finally { tf.close(); }
  await assert.rejects(prepare('x', { onReceipt: 42 }), { name: 'InputError', code: 'bad_option' });
  let invoked = false;
  await assert.rejects(prepare('x', { get onReceipt() { invoked = true; return () => {}; } }),
    { name: 'InputError', code: 'bad_option' });
  assert.equal(invoked, false);
});

test('provider preparation accepts a per-call hook without serializing it', { timeout: 5000 }, async () => {
  const defaults = [], calls = [];
  const body = { model: 'gpt-4o', messages: [] };
  const tf = new Tokenfold({ onReceipt: receipt => defaults.push(receipt) });
  const d = await tf.prepareRequest(body, { protocol: 'openai_chat', onReceipt: receipt => calls.push(receipt) });
  assert.equal(d.output, body);
  assert.equal(defaults.length, 0);
  assert.deepEqual(calls.map(receipt => receipt.request_id), [d.receipt.request_id]);
  assert.ok(d.receipt.request_id);
  // An async rejection is isolated, and even a pending hook cannot delay the decision.
  let reject;
  const pending = new Promise((_, fail) => { reject = fail; });
  await tf.prepare('x', { onReceipt: () => pending });
  assert.equal(tf.stats().hook_errors, 0);
  reject(Error('hook-private error'));
  await Promise.resolve();
  assert.equal(tf.stats().hook_errors, 1);
  tf.close();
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

test('pre-aborted prepare and prepareRequest reject with the original reason', async () => {
  const reason = { label: 'caller stopped' };
  const signal = AbortSignal.abort(reason);
  const tf = new Tokenfold();
  try {
    await assert.rejects(tf.prepare('text', { signal }), error => error === reason);
    await assert.rejects(tf.prepareRequest({ model: 'gpt-4o', messages: [] }, {
      protocol: 'openai_chat', signal,
    }), error => error === reason);
    assert.equal(tf.stats().calls, 0);
    for (const fake of [{ aborted: true }, Object.create(AbortSignal.prototype)]) {
      await assert.rejects(tf.prepare('text', { signal: fake }), { name: 'InputError', code: 'bad_option' });
    }
  } finally { tf.close(); }
});

test('native preparation cancelled before commitment does not report or publish originals', async () => {
  const proto = native()._SdkClient.prototype;
  const originals = [
    ['prepareJson', proto.prepareJson],
    ['prepareRequestJson', proto.prepareRequestJson],
  ];
  const gate = Promise.withResolvers();
  const queued = [];
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-sdk-cancel-'));
  const hooks = [];
  const tf = new Tokenfold({ store: true, dataDir, onReceipt: receipt => hooks.push(receipt) });
  const input = Array.from({ length: 28 }, (_, id) => ({ id, note: 'bounded fixture words, '.repeat(28) }));
  const abort = new AbortController();
  abort.signal.addEventListener('abort', event => event.stopImmediatePropagation(), { once: true });
  const reason = new Error('fixture cancelled');
  const options = { fidelity: 'reversible', policy: { keepRatio: 0.35, deadlineMs: 4000 } };
  try {
    for (const [method, original] of originals) {
      proto[method] = function (...args) {
        // Let the abort win deterministically before a native worker can commit.
        const task = gate.promise.then(() => original.apply(this, args));
        queued.push(task);
        return task;
      };
    }
    const pending = tf.prepare(input, { ...options, signal: abort.signal });
    abort.abort(reason);
    await assert.rejects(pending, error => error === reason);
    assert.deepEqual(hooks, []);
    assert.equal(tf.stats().calls, 0);
    assert.ok(!readdirSync(dataDir, { recursive: true }).some(name => name.endsWith('.bin')));
    const request = { model: 'gpt-4o', messages: [
      { role: 'assistant', tool_calls: [{ id: 'fixture', type: 'function', function: { name: 'lookup', arguments: '{}' } }] },
      { role: 'tool', tool_call_id: 'fixture', content: JSON.stringify(input) },
    ] };
    const requestAbort = new AbortController();
    const pendingRequest = tf.prepareRequest(request, { protocol: 'openai_chat', signal: requestAbort.signal });
    requestAbort.abort(reason);
    await assert.rejects(pendingRequest, error => error === reason);
    assert.equal(queued.length, 2);
    gate.resolve();
    for (const wire of await Promise.all(queued)) {
      assert.equal(JSON.parse(wire).error.code, 'cancelled');
    }
    assert.equal(tf.stats().calls, 0);
    assert.deepEqual(hooks, []);
    assert.ok(!readdirSync(dataDir, { recursive: true }).some(name => name.endsWith('.bin')));
    const retry = await tf.prepare(input, { ...options, signal: new AbortController().signal });
    assert.equal(retry.changed, true);
    assert.match(retry.output, /\$tf_ref/);
    assert.equal(hooks.length, 1);
  } finally {
    gate.resolve();
    for (const [method, original] of originals) proto[method] = original;
    await Promise.allSettled(queued);
    tf.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('abort does not wait for an unsettled native task, but cannot revoke a committed decision', async () => {
  const proto = native()._SdkClient.prototype;
  const prepareJson = proto.prepareJson;
  const tf = new Tokenfold();
  const reason = { aborted: true };
  let release, underlying;
  try {
    const gate = new Promise(resolve => { release = resolve; });
    proto.prepareJson = function (...args) {
      underlying = gate.then(() => prepareJson.apply(this, args));
      return underlying;
    };
    const queued = new AbortController();
    const pending = tf.prepare('queued text', { signal: queued.signal });
    queued.abort(reason);
    const settled = pending.then(() => false, value => value === reason);
    assert.equal(await Promise.race([settled, new Promise(resolve => setImmediate(() => resolve(false)))]), true);
    release();
    await underlying;
    assert.equal(tf.stats().calls, 0);

    let committed;
    const ready = new Promise(resolve => { committed = resolve; });
    const delivery = new Promise(resolve => { release = resolve; });
    proto.prepareJson = async function (...args) {
      const wire = await prepareJson.apply(this, args);
      committed();
      await delivery;
      return wire;
    };
    const late = new AbortController();
    const completed = tf.prepare('committed text', { signal: late.signal });
    await ready;
    late.abort(reason);
    release();
    assert.equal((await completed).output, 'committed text');
    assert.equal(tf.stats().calls, 1);
  } finally {
    release?.();
    proto.prepareJson = prepareJson;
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

test('retrieval is opt-in and counts parallel lookup outcomes', async () => {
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
    await assert.rejects(tf.restore(reference, { protocol: null }), { code: 'bad_option' });
    assert.deepEqual(tf.stats().retrieval, { hit: 0, miss: 0, expired: 0 });
    assert.deepEqual(JSON.parse(await tf.restore(reference, { query: 'record' })), rows[index]);
    await assert.rejects(tf.restore(reference, { query: 'nonmatching' }), { name: 'MissingError', code: 'not_found' });
    assert.deepEqual(tf.stats().retrieval, { hit: 1, miss: 1, expired: 0 });

    const expired = marked.slice(index + 1).find(row => '$tf_ref' in row).$tf_ref;
    // Age one real SDK entry in this disposable store without racing a short TTL.
    const metadata = join(dataDir, 'retrieve', 'facade', `${expired.hash}.meta.json`);
    const entry = JSON.parse(readFileSync(metadata, 'utf8'));
    assert.ok(entry.ttl_seconds > 0);
    writeFileSync(metadata, JSON.stringify({ ...entry, stored_at_unix: 1 }));
    const expiredRef = JSON.stringify(expired);
    const absentRef = JSON.stringify({ ...expired, hash: '0'.repeat(64) });
    const batch = await Promise.all(Array.from({ length: 4 }, async () => {
      const hit = tf.restore(reference, { query: 'record' }).then(JSON.parse);
      const miss = assert.rejects(tf.restore(absentRef), { name: 'MissingError', code: 'not_found' });
      const stale = assert.rejects(tf.restore(expiredRef), { name: 'MissingError', code: 'expired' });
      const [row] = await Promise.all([hit, miss, stale]);
      return row;
    }));
    assert.deepEqual(batch, Array(4).fill(rows[index]));
    assert.deepEqual(tf.stats().retrieval, { hit: 5, miss: 5, expired: 4 });
    assert.equal(tf.stats().calls, 1);

    const other = new Tokenfold({ store: true, namespace: 'other', dataDir });
    try {
      for (const text of [reference, absentRef, expiredRef]) {
        await assert.rejects(other.restore(text), { name: 'RefusedError', code: 'namespace_denied' });
      }
      assert.deepEqual(other.stats().retrieval, { hit: 0, miss: 0, expired: 0 });
    } finally { other.close(); }
    tf.close();
    await assert.rejects(tf.restore(reference), { name: 'UnavailableError', code: 'closed' });
    assert.deepEqual(tf.stats().retrieval, { hit: 5, miss: 5, expired: 4 });
  } finally {
    tf.close();
    rmSync(dataDir, { recursive: true });
  }
  assert.throws(() => sdk.retrieveTool('unrecognized'), { name: 'InputError', code: 'bad_option' });
});
