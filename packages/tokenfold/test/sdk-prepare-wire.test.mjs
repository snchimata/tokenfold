import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import * as tf from '../dist/index.js';
import { native } from '../dist/native.js';

const fixtureRoot = new URL('../../../tests/fixtures/sdk-prepare/', import.meta.url);

test('public root exposes the new in-process SDK, not the old CLI or fit API', async () => {
  for (const name of ['prepare', 'prepareRequest', 'restore', 'retrieveTool', 'stats', 'Tokenfold']) {
    assert.equal(typeof tf[name], 'function', name);
  }
  for (const name of ['fit', 'Receipt', 'EncodingCounter', 'InstallationError']) {
    assert.equal(name in tf, false, name);
  }
  await assert.rejects(import('tokenfold/cli'), { code: 'ERR_PACKAGE_PATH_NOT_EXPORTED' });
  const lowlevel = await import('tokenfold/lowlevel');
  assert.equal(lowlevel.detect(Uint8Array.of(0, 255)), 'binary');
  assert.equal((await tf.prepare({ answer: 42 })).output, '{"answer":42}');
});

function withoutUnitTiming(reply) {
  for (const unit of reply.receipt.units ?? []) {
    assert.ok(Number.isSafeInteger(unit.elapsed_micros));
    delete unit.elapsed_micros;
  }
  return reply;
}

test('private prepare matches the shared wire fixtures and optional installed Python', async () => {
  const fixtures = ['lossless.json', 'modes.json', 'requests.json', 'gemini.json'].flatMap(name =>
    JSON.parse(readFileSync(new URL(name, fixtureRoot), 'utf8')));
  const callInputs = fixtures.map(({ call }) => [Object.hasOwn(call, 'protocol'), JSON.stringify(call)]);
  const python = process.env.TOKENFOLD_TEST_PARITY_PYTHON;
  const fromPython = python ? JSON.parse(execFileSync(python, ['-I', '-c', `
import json, sys
from tokenfold import _native
print(json.dumps([json.loads((_native._sdk_prepare_request_json if is_request else _native._sdk_prepare_json)(wire))
                  for is_request, wire in json.load(sys.stdin)]))
`], { input: JSON.stringify(callInputs), encoding: 'utf8' })) : undefined;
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
    if (isRequest) {
      const { protocol, request } = fixture.call;
      const simulation = JSON.parse(execFileSync(process.env.TOKENFOLD_TEST_BINARY,
        ['simulate', '--protocol', protocol], { input: request, encoding: 'utf8' }));
      const observed = JSON.parse(await prepare(JSON.stringify({ protocol, request, options: { mode: 'observe' } })));
      assert.deepEqual(withoutUnitTiming(simulation).receipt, withoutUnitTiming(observed).receipt, fixture.name);
      assert.equal(simulation.tokens_before, reply.receipt.original_tokens, fixture.name);
      assert.equal(simulation.tokens_after, reply.receipt.compressed_tokens, fixture.name);
      assert.equal(simulation.would_save, reply.receipt.original_tokens - reply.receipt.compressed_tokens, fixture.name);
      assert.equal(simulation.exact, reply.exact, fixture.name);
      assert.equal('output' in simulation, false);
    }
  }
});

test('private custom counting follows the shared text and request transcripts', async () => {
  const fixtures = JSON.parse(readFileSync(new URL('counter.json', fixtureRoot), 'utf8'));
  for (const fixture of fixtures) {
    const session = await native()._sdkBeginPrepare(JSON.stringify(fixture.call), fixture.counter_id, fixture.request);
    await assert.rejects(session.finish(), /InvalidSdkStep/);
    let action = JSON.parse(await session.action());
    for (const [index, expected] of fixture.actions.entries()) {
      assert.deepEqual(action, { action: 'count', candidate_id: index + 1, counter_id: fixture.counter_id,
        purpose: expected.purpose, scope: fixture.scope, payload: expected.payload });
      action = JSON.parse(await session.step(JSON.stringify({ candidate_id: action.candidate_id,
        counter_id: fixture.counter_id, tokens: expected.tokens, basis: 'exact' })));
    }
    assert.deepEqual(action, {action: 'done'});
    const reply = JSON.parse(await session.finish());
    for (const [key, expected] of Object.entries(fixture.expected)) assert.deepEqual(reply[key], expected);
    assert.equal(reply.receipt.sdk_accounting.counter_id, fixture.counter_id);
    assert.equal(reply.receipt.budget, null);
    await assert.rejects(session.finish(), /InvalidSdkStep/);
  }
});

test('private restore follows the shared wire fixtures', async () => {
  const fixtures = JSON.parse(readFileSync(new URL('restore.json', fixtureRoot), 'utf8'));
  for (const { name, call, expected } of fixtures) {
    assert.deepEqual(JSON.parse(await native()._sdkRestoreJson(JSON.stringify(call))), expected, name);
  }
});

test('private restore refuses oversized expansion without output', async () => {
  const text = `__tf_logfold1__\n["${'a'.repeat(1024)}"]${'\n0'.repeat(8193)}`;
  const reply = JSON.parse(await native()._sdkRestoreJson(JSON.stringify({text})));
  assert.deepEqual(Object.keys(reply), ['error']);
  assert.equal(reply.error.code, 'too_large');
  assert.equal(reply.error.class, 'refused_error');
});

test('private retrieval tool definitions match shared wire fixtures', () => {
  for (const {protocol, expected} of JSON.parse(readFileSync(new URL('retrieval-tools.json', fixtureRoot), 'utf8'))) {
    const definition = native()._sdkRetrieveToolJson(protocol);
    assert.deepEqual(definition == null ? null : JSON.parse(definition), expected, protocol);
  }
});

test('composed native client counts stepped results and closes', async () => {
  const Client = native()._SdkClient;
  const client = new Client('{"defaults":{"mode":"observe"}}');
  const wire = JSON.stringify({input: {kind: 'text', text: '{ "a" : 1 }'}});
  assert.equal(JSON.parse(await client.prepareJson(wire)).mode, 'observe');
  const session = await client.beginPrepare(wire, 'test', false);
  for (const [index, tokens] of [10, 6].entries()) {
    await session.step(JSON.stringify({candidate_id: index + 1, counter_id: 'test', tokens, basis: 'exact'}));
  }
  assert.equal(JSON.parse(await session.finish()).would_save, 4);
  const totals = JSON.parse(client.statsJson());
  assert.equal(totals.calls, 2);
  assert.equal(totals.saved, 0);
  assert.ok(totals.would_save >= 4);
  client.close();
  assert.equal(JSON.parse(await client.prepareJson(wire)).error.code, 'closed');
  assert.deepEqual(JSON.parse(client.statsJson()), totals);
});

test('public HTML extraction restores omitted markup and line endings', async () => {
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-html-'));
  const client = new tf.Tokenfold({ store: true, dataDir });
  try {
    const links = Array.from({ length: 180 }, (_, i) => 'navigation link ' + i + '\r\n').join('');
    const page = '<!doctype html><html><body><nav>' + links + '</nav><main><p>Visible text</p></main></body></html>';
    const options = { compressors: ['html_extract'], fidelity: 'reversible', policy: { keepRatio: 0.3 } };
    assert.equal((await client.prepare(page, { ...options, mode: 'observe' })).output, page);
    const result = await client.prepare(page, options);
    assert.equal(result.changed, true);
    assert.match(result.output, /Visible text/);
    assert.doesNotMatch(result.output, /navigation link/);
    assert.equal(await client.restore(result.output), page);
  } finally {
    client.close();
    rmSync(dataDir, { recursive: true, force: true });
  }
});

test('private reversible prepare publishes restorable markers', async () => {
  const dataDir = mkdtempSync(join(tmpdir(), 'tokenfold-native-reversible-'));
  try {
    const detail = JSON.stringify('Keep the entire original record. '.repeat(24));
    const rows = Array.from({length: 20}, (_, i) =>
      `{"id":${18446744073709551615n - BigInt(i)},"detail":${detail}}`);
    const text = `{"rows":[${rows.join(',')}]}`;
    const store = {namespace: 'sdk', data_dir: dataDir};
    const decision = JSON.parse(await native()._sdkPrepareJson(JSON.stringify({
      input: {kind: 'text', text}, store, options: {fidelity: 'reversible', policy: {keep_ratio: 0.4}},
    })));
    assert.ok(decision.receipt.retrieval.marker_count > 1);
    const restored = await native()._sdkRestoreJson(JSON.stringify({text: decision.output, store}));
    assert.deepEqual(JSON.parse(restored), {output: text});

    const request = JSON.stringify({
      model: 'gpt-4o-2024-08-06',
      messages: [
        {role: 'assistant', tool_calls: [{id: 'result-1', type: 'function', function: {name: 'queue', arguments: '{}'}}]},
        {role: 'tool', tool_call_id: 'result-1', content: text},
      ],
      tools: [JSON.parse(native()._sdkRetrieveToolJson('openai_chat'))],
    });
    const requestStore = {...store, data_dir: join(dataDir, 'request')};
    const Client = native()._SdkClient;
    const restoreClient = new Client(JSON.stringify({store: true, ...requestStore,
      defaults: {format: 'json', fidelity: 'reversible', policy: {keep_ratio: 0.4}},
    }));
    const other = new Client('{}');
    const prepared = JSON.parse(await restoreClient.prepareRequestJson(JSON.stringify({protocol: 'openai_chat', request})));
    assert.ok(prepared.receipt.retrieval.marker_count > 1);
    const marked = JSON.parse(prepared.output).messages[1].content;
    assert.equal(prepared.output, request.replace(JSON.stringify(text), JSON.stringify(marked)));
    assert.deepEqual(JSON.parse(await native()._sdkRestoreJson(
      JSON.stringify({text: marked, store: requestStore}))), {output: text});
    const markedRows = JSON.parse(marked).rows;
    const index = markedRows.findIndex(row => '$tf_ref' in row);
    const args = {ref: JSON.stringify(markedRows[index].$tf_ref), query: 'record'};
    const retrieved = JSON.parse(await restoreClient.restoreJson(
      JSON.stringify({text: args.ref, query: args.query}))).output;
    assert.equal(retrieved, rows[index]);
    const miss = JSON.parse(await restoreClient.restoreJson(
      JSON.stringify({text: args.ref, query: 'nonmatching'})));
    assert.equal(miss.error.code, 'not_found');
    const stats = JSON.parse(restoreClient.statsJson());
    assert.equal(stats.calls, 1);
    assert.equal(stats.changed, 1);
    assert.deepEqual(stats.retrieval, {hit: 1, miss: 1, expired: 0});
    assert.deepEqual(JSON.parse(other.statsJson()).retrieval, {hit: 0, miss: 0, expired: 0});
    const body = JSON.parse(prepared.output);
    body.messages.push(
      {role: 'assistant', tool_calls: [{id: 'retrieve-1', type: 'function',
        function: {name: body.tools[0].function.name, arguments: JSON.stringify(args)}}]},
      {role: 'tool', tool_call_id: 'retrieve-1', content: retrieved},
    );
    const followUp = JSON.stringify(body);
    const guarded = JSON.parse(await native()._sdkPrepareRequestJson(JSON.stringify({
      protocol: 'openai_chat', request: followUp, store: requestStore,
      options: {fidelity: 'reversible', policy: {keep_ratio: 0.4}},
    })));
    assert.equal(guarded.output, followUp);
    assert.equal(guarded.receipt.units.at(-1).skip_reason, 'retrieve_loop_guard');

    body.messages.at(-2).tool_calls[0].function.name = 'queue';
    const unnamedReplay = JSON.stringify(body);
    const byHash = JSON.parse(await native()._sdkPrepareRequestJson(JSON.stringify({
      protocol: 'openai_chat', request: unnamedReplay, store: requestStore,
      options: {fidelity: 'reversible', policy: {keep_ratio: 0.4}},
    })));
    assert.equal(byHash.output, unnamedReplay);
    assert.equal(byHash.receipt.units.at(-1).skip_reason, 'stored_original');
  } finally {
    rmSync(dataDir, {recursive: true});
  }
});

test('Responses search folding preserves prefixes and restores each result across raw and prepared histories', async () => {
  const fixture = new URL('../../../eval/research/replay_holdouts/codex-search.json', import.meta.url);
  const { envelope, appended } = JSON.parse(readFileSync(fixture, 'utf8'));
  assert.equal(appended.length, 3);
  const protocol = 'openai_responses';
  const options = { protocol, compressors: ['mixed_sections', 'log_field_fold'] };
  let original = { ...envelope, input: [] };
  let carried = [];
  let prefix = JSON.stringify(original).slice(0, -2);
  for (const turn of appended) {
    original = { ...envelope, input: [...original.input, ...turn] };
    const before = JSON.stringify(original);
    assert.equal(JSON.stringify((await tf.prepareRequest(original, { protocol })).output), before);
    const { output } = await tf.prepareRequest(original, options);
    const replay = await tf.prepareRequest({ ...envelope, input: [...carried, ...turn] }, options);
    const wire = JSON.stringify(output);
    assert.equal(JSON.stringify(replay.output), wire);
    assert.ok(wire.startsWith(prefix));
    prefix = wire.slice(0, -2);
    carried = output.input;
    const restored = structuredClone(output);
    for (const [index, item] of restored.input.entries()) {
      if (item.type !== 'function_call_output') continue;
      assert.ok(item.output.length < original.input[index].output.length);
      item.output = await tf.restore(item.output);
    }
    assert.equal(JSON.stringify(restored), before);
  }
});

test('typed Gemini preparation keeps already-compact objects and matches the native wire', async () => {
  const [{ call }] = JSON.parse(readFileSync(new URL('gemini.json', fixtureRoot), 'utf8'));
  const body = JSON.parse(call.request);
  const decision = await tf.prepareRequest(body, { protocol: 'gemini_generate', mode: 'observe' });
  assert.equal(decision.output, body);
  assert.equal(decision.changed, false);
  assert.equal(decision.exact, false);
  assert.equal(decision.would_save, 0);
  assert.equal(decision.receipt.output_encoding, 'json');
  const serialized = JSON.parse(await native()._sdkPrepareRequestJson(JSON.stringify({
    protocol: 'gemini_generate', request: JSON.stringify(body), options: { mode: 'observe' },
  })));
  for (const key of ['tokens_before', 'tokens_after', 'would_save', 'changed', 'exact', 'mode']) {
    assert.equal(decision[key], serialized[key], key);
  }
  assert.deepEqual(JSON.parse(serialized.output), body);
});

test('raw Gemini document parts stay opaque and cannot certify a hard budget', async () => {
  const request = '{ "contents": [{"role":"user","parts":[{"fileData":{"mimeType":"application/pdf","fileUri":"gs://fixture/private-file"}}]}] }';
  const options = { protocol: 'gemini_generate' };
  const decision = await tf.prepareRequestJson(request, options);
  assert.equal(decision.output, request);
  assert.equal(decision.exact, false);
  assert.deepEqual(decision.receipt.passthrough, [{
    kind: 'document', path: '/contents/0/parts/0', token_count: { basis: 'unavailable', tokens: null },
  }]);
  assert.doesNotMatch(JSON.stringify(decision.receipt), /private-file/);
  await assert.rejects(tf.prepareRequestJson(request, { ...options, targetTokens: 4000, requireTarget: true }),
    error => error instanceof tf.BudgetError && error.code === 'unknown' &&
      !JSON.stringify(error.receipt).includes('private-file'));
});

test('public raw Gemini preparation commits only the verified JSON bytes', async () => {
  const [{ call, expected }] = JSON.parse(readFileSync(new URL('gemini.json', fixtureRoot), 'utf8'));
  const options = { protocol: 'gemini_generate' };
  const original = ' \n' + call.request + '\n ';
  const exact = ' \n' + expected.output + '\n ';
  const edited = await tf.prepareRequestJson(original, options);
  assert.equal(edited.output, exact);
  assert.equal(edited.changed, true);
  assert.equal(edited.receipt.output_encoding, 'json');
  assert.equal(edited.exact, false);
  const inspected = [];
  const protectedRaw = await tf.prepareRequestJson(original, { ...options, protect(unit) {
    inspected.push(unit);
    return true;
  } });
  assert.deepEqual(inspected.map(unit => unit.kind), ['json_object']);
  assert.equal(protectedRaw.output, original);
  assert.equal(protectedRaw.changed, false);
  const client = new tf.Tokenfold({ fidelity: 'lossy', allowUnrecoverable: true, representation: 'folded' });
  assert.equal((await client.prepareRequestJson(original, options)).output, exact);
  const again = await client.prepareRequestJson(edited.output, options);
  assert.equal(again.output, exact);
  assert.equal(again.changed, false);
  const observed = await client.prepareRequestJson(original, { ...options, mode: 'observe' });
  assert.equal(observed.output, original);
  assert.ok(observed.would_save > 0);
  assert.equal((await client.prepareRequestJson(original, { ...options, mode: 'passthrough' })).output, original);
  assert.equal((await client.prepareRequestJson(original, {
    ...options, policy: { frozenPrefixMessages: 2 },
  })).output, original);
  const seen = [];
  await tf.prepareRequestJson(original, { ...options, onReceipt: receipt => seen.push(receipt.request_id) });
  assert.equal(seen.length, 1);
  const controller = new AbortController();
  const reason = Error('fixture aborted');
  controller.abort(reason);
  await assert.rejects(tf.prepareRequestJson(original, { ...options, signal: controller.signal }), error => error === reason);
});

test('public raw Gemini rejects malformed input and unsupported preparation options', async () => {
  const options = { protocol: 'gemini_generate' };
  const [{ call }] = JSON.parse(readFileSync(new URL('gemini.json', fixtureRoot), 'utf8'));
  for (const body of ['{', '[]', '{ "contents":[],"contents":[] }', '\ud800', {}]) {
    await assert.rejects(tf.prepareRequestJson(body, options), { code: 'not_json' });
  }
  const secret = 'fixture-credential-must-not-echo';
  await assert.rejects(tf.prepareRequestJson(`{"contents":[],"secret":"${secret}"`, options), error => {
    assert.equal(error.code, 'not_json');
    assert.equal(error.receipt, undefined);
    assert.ok(!String(error).includes(secret));
    return true;
  });
  await assert.rejects(tf.prepareRequestJson(call.request, { protocol: 'openai_chat' }), { code: 'bad_option' });
  await assert.rejects(tf.prepareRequestJson(call.request, { ...options, fidelity: 'lossy' }), { code: 'bad_option' });
  await assert.rejects(tf.prepareRequestJson(call.request, {
    ...options, policy: { compressSystem: true },
  }), { code: 'bad_option' });
  await assert.rejects(tf.prepareRequestJson('é'.repeat(4 * 1024 * 1024 + 1), options), { code: 'too_large' });
});
