import assert from 'node:assert/strict';
import test from 'node:test';
import * as tf from '../dist/index.js';

const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"rows":[1,2,3,4,5]}';
await tf.prepare('prewarm', { model: 'gpt-4o' });

class Resource {
  #calls = [];
  get calls() { return this.#calls; }
  constructor() {
    this.result = Object.assign(Promise.resolve('provider result'), {
      asResponse: () => 'raw response', withResponse: () => 'paired response',
    });
  }
  create(...args) {
    this.#calls.push(args);
    return this.result;
  }
}
class OpenAIShape {
  chat = { completions: new Resource() };
  responses = new Resource();
  embeddings = new Resource();
  get apiKey() { throw Error('wrapper must not read credentials'); }
}

function chat(content = original) {
  return { model: 'gpt-4o', messages: [
    { role: 'user', content: 'Choose a record.' },
    { role: 'assistant', tool_calls: [{ id: 'one', type: 'function', function: { name: 'lookup' } }] },
    { role: 'tool', tool_call_id: 'one', content },
  ] };
}

test('OpenAI Chat wrapper edits linked text without replacing the provider promise or original', () => {
  const source = new OpenAIShape();
  const wrapped = tf.wrap(source);
  assert.ok(wrapped instanceof OpenAIShape);
  assert.notEqual(wrapped, source);
  const providerOptions = { signal: new AbortController().signal };
  const body = { ...chat(), tools: [Symbol('opaque identity')], stream: true };
  const sent = wrapped.chat.completions.create(body, providerOptions);
  assert.equal(sent, source.chat.completions.result);
  assert.equal(sent.asResponse(), 'raw response');
  assert.equal(sent.withResponse(), 'paired response');
  const [[prepared, options]] = source.chat.completions.calls;
  assert.equal(prepared.messages[2].content, compact);
  assert.equal(prepared.messages[0], body.messages[0]);
  assert.equal(prepared.messages[1], body.messages[1]);
  assert.equal(prepared.tools, body.tools);
  assert.equal(prepared.stream, true);
  assert.equal(options, providerOptions);
  assert.equal(body.messages[2].content, original);
  source.chat.completions.create(body, providerOptions);
  assert.equal(source.chat.completions.calls[1][0], body);
  const embedding = { input: Symbol('opaque') };
  assert.equal(wrapped.embeddings.create(embedding), source.embeddings.result);
  assert.equal(source.embeddings.calls[0][0], embedding);
});

test('wrapper protects before applying patches and forwards unchanged on hook failure', () => {
  const source = new OpenAIShape();
  const body = chat();
  const seen = [];
  const owner = new tf.Tokenfold({ protect(unit) { seen.push(unit.tool); return false; } });
  try {
    for (const protect of [() => true, () => { throw Error('sensitive'); }, () => false]) {
      const wrapped = owner.wrap(source, { protect, policy: { deadlineMs: 3000 } });
      assert.equal(wrapped.chat.completions.create(body), source.chat.completions.result);
    }
    const calls = source.chat.completions.calls;
    assert.deepEqual(seen, ['lookup', 'lookup', 'lookup']);
    assert.equal(calls[0][0], body);
    assert.equal(calls[1][0], body);
    assert.equal(calls[2][0].messages[2].content, compact);
  } finally { owner.close(); }
});

test('Responses wrapper keeps reasoning and unrecognized SDK fields untouched', () => {
  const source = new OpenAIShape();
  const wrapped = tf.wrap(source);
  const reasoning = { type: 'reasoning', id: 'id', encrypted_content: 'signed opaque data' };
  const body = { model: 'gpt-4o', input: [
    reasoning,
    { type: 'function_call', call_id: 'one', name: 'lookup', arguments: 'opaque arguments' },
    { type: 'function_call_output', call_id: 'one', output: original },
  ] };
  assert.equal(wrapped.responses.create(body), source.responses.result);
  const prepared = source.responses.calls[0][0];
  assert.equal(prepared.input[0], reasoning);
  assert.equal(prepared.input[1], body.input[1]);
  assert.equal(prepared.input[2].output, compact);
  assert.equal(body.input[2].output, original);
});

test('wrapper does not prepare opted-out, capped, protected, or unsupported shapes', () => {
  const source = new OpenAIShape();
  const wrapped = tf.wrap(source);
  const protectedBody = chat([{ type: 'text', text: original, prompt_cache_breakpoint: {} }]);
  const bigBody = chat(original.repeat(5000));
  const opaque = Object.assign(Object.create({ toJSON() { throw Error('opaque'); } }), chat());
  const serializes = { ...chat(), toJSON() { throw Error('serialization hook'); } };
  const accessor = chat();
  Object.defineProperty(accessor.messages[2], 'content', { enumerable: true, get() { throw Error('getter'); } });
  const unrelatedAccessor = chat();
  let accessed = false;
  Object.defineProperty(unrelatedAccessor, 'unrelated', { enumerable: true, get() { accessed = true; return this; } });
  const planOnly = tf.wrap(source, { mode: 'observe' });
  const originalEnv = process.env.TOKENFOLD_SDK_OFF;
  try {
    process.env.TOKENFOLD_SDK_OFF = '1';
    const off = chat();
    wrapped.chat.completions.create(off);
    assert.equal(source.chat.completions.calls.at(-1)[0], off);
    delete process.env.TOKENFOLD_SDK_OFF;
    for (const body of [protectedBody, bigBody, opaque, accessor, serializes, unrelatedAccessor]) {
      wrapped.chat.completions.create(body);
      assert.ok(source.chat.completions.calls.at(-1)[0] === body, 'expected the original request object');
    }
    assert.equal(accessed, false);
    const body = chat();
    planOnly.chat.completions.create(body);
    assert.equal(source.chat.completions.calls.at(-1)[0], body);
    const aborted = new AbortController();
    aborted.abort();
    wrapped.chat.completions.create(body, { signal: aborted.signal });
    assert.equal(source.chat.completions.calls.at(-1)[0], body);
    wrapped.chat.completions.create(body, { body: {} });
    assert.equal(source.chat.completions.calls.at(-1)[0], body);
  } finally {
    if (originalEnv === undefined) delete process.env.TOKENFOLD_SDK_OFF;
    else process.env.TOKENFOLD_SDK_OFF = originalEnv;
  }
});

test('wrapper fails closed on unsupported clients and options', () => {
  assert.throws(() => tf.wrap({}), { code: 'unknown_client' });
  assert.throws(() => tf.wrap(new OpenAIShape(), { targetTokens: 30 }), { code: 'bad_option' });
  assert.throws(() => tf.wrap(new OpenAIShape(), { policy: { compressSystem: true } }), { code: 'bad_option' });
  const explicit = new tf.Tokenfold({ onReceipt() {} });
  try { assert.throws(() => explicit.wrap(new OpenAIShape()), { code: 'bad_option' }); }
  finally { explicit.close(); }
});

test('an explicit protocol or frozen prefix never opt other provider paths into rewriting', () => {
  const source = new OpenAIShape();
  const wrapped = tf.wrap(source, { protocol: 'openai_chat', policy: { frozenPrefixMessages: 3 } });
  const body = chat();
  wrapped.chat.completions.create(body);
  assert.equal(source.chat.completions.calls[0][0], body);
  assert.equal(wrapped.responses, source.responses);
});

test('wide edited objects and arrays pass through without cloning or planning', () => {
  const source = new OpenAIShape();
  const client = new tf.Tokenfold();
  try {
    const wrapped = client.wrap(source);
    const wideObject = chat();
    const wideArray = chat();
    for (let i = 0; i < 300; i++) wideObject[`extra${i}`] = { id: i };
    for (let i = 0; i < 32; i++) wideArray.messages[`extra${i}`] = { id: i };
    const baseline = client.stats().calls;
    for (const body of [wideObject, wideArray]) {
      wrapped.chat.completions.create(body);
      assert.ok(source.chat.completions.calls.at(-1)[0] === body, 'expected the original request object');
    }
    assert.equal(client.stats().calls, baseline);
  } finally { client.close(); }
});
