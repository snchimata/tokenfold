import assert from 'node:assert/strict';
import test from 'node:test';
import { prepare, prepareRequest, Tokenfold, wrap } from '../dist/index.js';

const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"rows":[1,2,3,4,5]}';
await prepare('prewarm', { model: 'gpt-4o' });

class GatewayV4 {
  specificationVersion = 'v4';
  modelId = 'synthetic/test';
  #calls = [];
  get provider() { return 'gateway'; }
  get calls() { return this.#calls; }
  get apiKey() { throw Error('never inspect authentication'); }
  generated = { then() { throw Error('Tokenfold must not await the provider'); } };
  streamed = Promise.resolve({ stream: new ReadableStream() });
  doGenerate(...args) {
    this.#calls.push(args);
    return this.generated;
  }
  doStream(...args) {
    this.#calls.push(args);
    return this.streamed;
  }
}
const lookup = (id, toolName = 'lookup') => ({ type: 'tool-call', toolCallId: id, toolName, input: { key: null } });
const result = (id, toolName = 'lookup') => ({
  type: 'tool-result', toolCallId: id, toolName, output: { type: 'text', value: original },
});
function request() {
  return {
    prompt: [
      { role: 'system', content: 'immutable instructions', providerOptions: { anthropic: { cacheControl: { type: 'ephemeral' } } } },
      { role: 'assistant', content: [
        { type: 'reasoning', text: 'history', providerOptions: { anthropic: { signature: 'keep/signature' } } },
        lookup('older'),
      ] },
      { role: 'tool', content: [result('older')] },
      { role: 'user', content: [{ type: 'text', text: 'please check both' }] },
      { role: 'assistant', content: [lookup('next1'), lookup('next2', 'status')] },
      { role: 'tool', content: [result('next2', 'status'), result('next1')] },
    ],
    tools: [{ type: 'function', name: 'lookup', inputSchema: { type: 'object' } }],
    headers: { 'x-fixture': 'kept' },
    abortSignal: new AbortController().signal,
  };
}
const options = { protocol: 'ai_sdk' };
const newest = request => request.prompt.at(-1).content;

test('Gateway V4 edits only freshest scalar output and returns both native handles by identity', async () => {
  const source = new GatewayV4();
  const model = wrap(source, options);
  assert.ok(model instanceof GatewayV4);
  const body = request();
  const generated = model.doGenerate(body);
  const streamed = model.doStream(body);
  assert.equal(generated, source.generated);
  assert.equal(streamed, source.streamed);
  assert.equal((await streamed).stream, (await source.streamed).stream);
  assert.equal(source.calls.length, 2);
  for (const [actual] of source.calls) {
    assert.notEqual(actual, body);
    for (const key of ['headers', 'tools', 'abortSignal']) assert.equal(actual[key], body[key]);
    for (const [index, row] of body.prompt.slice(0, -1).entries()) assert.equal(actual.prompt[index], row);
    assert.deepEqual(newest(actual).map(part => part.toolCallId), ['next2', 'next1']);
    assert.deepEqual(newest(actual).map(part => part.output.value), [compact, compact]);
  }
  assert.deepEqual(newest(body).map(part => part.output.value), [original, original]);
  source.doGenerate(body);
  assert.equal(source.calls.at(-1)[0], body);
});

test('Gateway V4 protects options, known cache and provider-owned groups, and ambiguous shape', () => {
  const source = new GatewayV4();
  const model = wrap(source, options);
  const variants = [
    body => { body.providerOptions = { gateway: { fallback: true } }; },
    body => { body.cachedContent = 'legacy-cache'; },
    body => { body.prompt.at(-1).providerOptions = { gateway: { metadata: true } }; },
    body => { newest(body)[0].output.providerOptions = { openai: { promptCacheBreakpoint: {} } }; },
    body => { body.prompt.at(-2).content[0].providerExecuted = true; },
    body => { body.prompt.at(-2).content[0].providerOptions = { anthropic: { signature: 'latest' } }; },
    body => { body.prompt.at(-2).content[0].signature = 'opaque'; },
    body => { body.tools.push({ type: 'provider', name: 'hosted' }); },
    body => { newest(body)[0].type = 'tool-approval-response'; },
    body => { newest(body)[0].output = { type: 'json', value: { unchanged: true } }; },
    body => { newest(body)[0].output = { type: 'error-text', value: original }; },
    body => { newest(body)[0].output = { type: 'content', value: [{ type: 'text', text: original }] }; },
    body => { body.prompt[1].content[1].toolCallId = 'next1'; },
    body => { body.prompt.push({ role: 'user', content: [{ type: 'text', text: 'new turn' }] }); },
    body => { newest(body)[0].toolCallId = 'next1'; },
    body => { newest(body)[0].toolName = 'other'; },
    body => { newest(body).pop(); },
    body => { body.prompt.at(-2).content[1].toolName = 'mcp__fs__read_file'; newest(body)[0].toolName = 'mcp__fs__read_file'; },
    body => { newest(body)[0].output.value = 'x'.repeat(33 * 1024); },
    body => { body.abortSignal = AbortSignal.abort(); },
  ];
  for (const alter of variants) {
    const body = request();
    alter(body);
    assert.equal(model.doGenerate(body), source.generated);
    assert.equal(source.calls.at(-1)[0], body);
  }
  const body = request();
  const frozen = new Tokenfold({ policy: { frozenPrefixMessages: body.prompt.length } }).wrap(source, options);
  frozen.doGenerate(body);
  assert.equal(source.calls.at(-1)[0], body);

  const includesLatest = wrap(source, { ...options, policy: { frozenPrefixMessages: body.prompt.length - 1 } });
  includesLatest.doGenerate(body);
  assert.equal(newest(source.calls.at(-1)[0])[0].output.value, compact);

  const excluded = wrap(source, { ...options, policy: { excludeTools: ['lookup'] } });
  excluded.doGenerate(body);
  assert.equal(source.calls.at(-1)[0], body);
  assert.throws(() => wrap(source), { code: 'unknown_client' });
  assert.throws(() => wrap(Object.assign(new GatewayV4(), { specificationVersion: 'v3' }), options), { code: 'unknown_client' });
  assert.throws(() => wrap(Object.defineProperty(new GatewayV4(), 'provider', { value: 'unknown' }), options), { code: 'unknown_client' });
});

test('manual Gateway prompt agrees with the wrapper without claiming full-prompt counts', async () => {
  const body = request();
  const model = new GatewayV4();
  wrap(model, options).doGenerate(body);
  const result = await prepareRequest(body.prompt, options);
  assert.deepEqual(result.output, model.calls[0][0].prompt);
  assert.equal(result.changed, true);
  assert.equal(result.kind, 'ai_sdk');
  assert.equal(result.mode, 'optimize');
  assert.equal(result.receipt.sdk_accounting.counter_id, 'tokenfold:wrapper-skeleton');
  assert.ok(Object.isFrozen(result.receipt));
  for (const field of ['tokens_before', 'tokens_after', 'saved', 'would_save', 'budget_status']) {
    assert.equal(result[field], null);
  }
  assert.equal(result.exact, false);
  assert.equal(result.output[0], body.prompt[0]);
  assert.equal(newest(body)[0].output.value, original);
  for (const extra of [{ mode: 'observe' }, { mode: 'passthrough' },
    { policy: { frozenPrefixMessages: body.prompt.length } }, { protect: () => true }]) {
    const kept = await prepareRequest(body.prompt, { ...options, ...extra });
    assert.equal(kept.changed, false);
    assert.equal(kept.output, body.prompt);
  }
});

test('manual Gateway prompts reject ambiguous inputs and plan only against pre-hook bytes', async () => {
  const client = new Tokenfold();
  const { prompt } = request();
  for (const extra of [{ targetTokens: 1 }, { counter: () => 1 }, { onReceipt() {} }]) {
    await assert.rejects(client.prepareRequest(prompt, { ...options, ...extra }), { code: 'bad_option' });
  }
  const changed = await client.prepareRequest(prompt, { ...options, protect() {
    prompt[0].content = 'mutated';
    return false;
  } });
  assert.equal(changed.output[0].content, 'immutable instructions');
  assert.equal(changed.output.at(-1).content[0].output.value, compact);
  prompt.at(-1).content[0].toolCallId = 'unknown';
  await assert.rejects(client.prepareRequest(prompt, options), { code: 'bad_input' });
  await client.close();
  await assert.rejects(client.prepareRequest(request().prompt, options));
});
