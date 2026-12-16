import assert from 'node:assert/strict';
import test from 'node:test';
import * as tf from '../dist/index.js';

const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"rows":[1,2,3,4,5]}';
await tf.prepare('prewarm', { model: 'claude-sonnet-4-6' });

class Messages {
  #calls = [];
  get calls() { return this.#calls; }
  promise = Object.assign(Promise.resolve('message'), { asResponse: () => 'raw' });
  handle = { finalMessage: () => this.promise };
  create(...args) {
    this.#calls.push(['create', ...args]);
    return this.promise;
  }
  stream(...args) {
    this.#calls.push(['stream', ...args]);
    this.create(...args);
    return this.handle;
  }
  countTokens(...args) {
    this.#calls.push(['count', ...args]);
    return this.promise;
  }
}
class AnthropicShape {
  messages = new Messages();
  beta = { messages: new Messages() };
  get apiKey() { throw Error('wrapper must not inspect credentials'); }
}
function body() {
  return {
    model: 'claude-sonnet-4-6',
    max_tokens: 1024,
    system: [{ type: 'text', text: 'system', cache_control: { type: 'ephemeral' } }],
    tools: [{ name: 'lookup', input_schema: { type: 'object' } }],
    messages: [
      { role: 'user', content: 'Find two records' },
      { role: 'assistant', content: [{ type: 'tool_use', name: 'lookup', id: 'older', input: {} }] },
      { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'older', content: original }] },
      { role: 'assistant', content: [
        { type: 'thinking', thinking: 'private', signature: 'signed/opaque' },
        { type: 'redacted_thinking', data: 'opaque' },
        { type: 'tool_use', id: 'next', name: 'lookup', input: { id: null },
          cache_control: { type: 'ephemeral' } },
      ] },
      { role: 'user', content: [
        { type: 'tool_result', tool_use_id: 'next', is_error: false, content: [
          { type: 'text', text: original },
          { type: 'image', source: { type: 'base64', media_type: 'image/png', data: 'AA==' } },
        ] },
        { type: 'text', text: 'Unrelated user text' },
      ] },
    ],
  };
}
const latest = request => request.messages.at(-1).content[0].content[0];

test('Anthropic create and convenience stream reuse the provider handles and preserve the prefix', () => {
  const source = new AnthropicShape();
  const wrapped = tf.wrap(source);
  const request = body();
  request.stream = true;
  const options = { signal: new AbortController().signal };
  assert.ok(wrapped instanceof AnthropicShape);
  assert.equal(wrapped.messages.create(request, options), source.messages.promise);
  assert.equal(wrapped.messages.stream(request, options), source.messages.handle);
  for (const [, sent, sentOptions] of source.messages.calls) {
    assert.notEqual(sent, request);
    assert.equal(latest(sent).text, compact);
    assert.equal(sentOptions, options);
    assert.equal(sent.system, request.system);
    assert.equal(sent.tools, request.tools);
    assert.equal(sent.stream, true);
    assert.deepEqual(Object.keys(latest(sent)), Object.keys(latest(request)));
    assert.equal(sent.messages.at(-1).content[0].tool_use_id, 'next');
    assert.equal(sent.messages.at(-1).content[0].content[1], request.messages.at(-1).content[0].content[1]);
    for (const [i, row] of request.messages.slice(0, -1).entries()) assert.equal(sent.messages[i], row);
  }
  assert.equal(latest(request).text, original);
  wrapped.messages.countTokens(request);
  assert.equal(source.messages.calls.at(-1)[1], request);
  wrapped.beta.messages.create(request);
  assert.equal(source.beta.messages.calls[0][1], request);
  source.messages.create(request);
  assert.equal(source.messages.calls.at(-1)[1], request);
});

test('Anthropic cached, unsupported, ambiguous and frozen inputs preserve the original object', () => {
  const source = new AnthropicShape();
  const wrapped = tf.wrap(source, { protocol: 'anthropic_messages' });
  const inputs = [
    request => { request.cache_control = { type: 'ephemeral' }; },
    request => { request.messages.at(-1).content.at(-1).cache_control = { type: 'ephemeral' }; },
    request => { latest(request).cache_control = { type: 'ephemeral' }; },
    request => { request.messages.at(-1).content[0].cache_control = { type: 'ephemeral' }; },
    request => { request.messages.at(-1).content[0].tool_use_id = null; },
    request => { request.messages.at(-1).content[0].is_error = true; },
    request => { latest(request).text = 'x'.repeat(33 * 1024); },
    request => { Object.defineProperty(latest(request), 'opaque', { get() { throw Error('not read'); } }); },
  ];
  for (const alter of inputs) {
    const request = body();
    alter(request);
    wrapped.messages.create(request);
    assert.equal(source.messages.calls.at(-1)[1], request);
  }
  const request = body();
  const frozen = new tf.Tokenfold({}).wrap(source, {
    protocol: 'anthropic_messages', policy: { frozenPrefixMessages: request.messages.length },
  });
  frozen.messages.create(request);
  assert.equal(source.messages.calls.at(-1)[1], request);
});
