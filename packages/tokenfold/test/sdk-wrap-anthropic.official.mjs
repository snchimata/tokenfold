// Runs only from the packed install's isolated, lockfile-pinned provider fixture.
import './official-sdk-egress.mjs';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import test from 'node:test';

const [{ default: Anthropic }, { prepare, wrap }] = await Promise.all([import('@anthropic-ai/sdk'), import('tokenfold')]);
const manifest = new URL('./node_modules/@anthropic-ai/sdk/package.json', import.meta.url);
assert.equal(JSON.parse(readFileSync(manifest, 'utf8')).version, '0.100.1');
assert.throws(() => createRequire(import.meta.url).resolve('zod'), { code: 'MODULE_NOT_FOUND' });

const model = 'claude-sonnet-4-6';
await prepare('prewarm', { model });
const original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"rows":[1,2,3,4,5]}';
const marker = { type: 'ephemeral' };
const body = {
  model, max_tokens: 1024,
  system: [{ type: 'text', text: 'system', cache_control: marker }],
  tools: [{ name: 'lookup', input_schema: { type: 'object' } }],
  messages: [
    { role: 'user', content: 'Ask for one record' },
    { role: 'assistant', content: [
      { type: 'thinking', thinking: 'opaque synthetic reasoning', signature: 'fixture/signature' },
      { type: 'tool_use', id: 'one', name: 'lookup', input: { id: null }, cache_control: marker },
    ] },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'one', content: original }] },
  ],
};
const answer = { type: 'message', id: 'msg_fixture', model, role: 'assistant',
  content: [{ type: 'text', text: 'fixture ok' }], stop_reason: 'end_turn', stop_sequence: null,
  usage: { input_tokens: 20, output_tokens: 4 } };
const events = [
  { type: 'message_start', message: { ...answer, content: [], stop_reason: null } },
  { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
  { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: 'fixture ok' } },
  { type: 'content_block_stop', index: 0 },
  { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage: { output_tokens: 4 } },
  { type: 'message_stop' },
];

function fixture() {
  const sent = [], handles = new Map();
  const key = 'synthetic-a47-fixture-only';
  const source = new Anthropic({
    apiKey: key,
    baseURL: 'https://anthropic-test.invalid',
    maxRetries: 0,
    fetch: async (url, init) => {
      assert.equal(String(url), 'https://anthropic-test.invalid/v1/messages');
      assert.equal(init.method, 'POST');
      assert.equal(new Headers(init.headers).get('x-api-key'), key);
      const payload = JSON.parse(init.body);
      sent.push(payload);
      return payload.stream ? new Response(events.map(event =>
        'event: ' + event.type + '\ndata: ' + JSON.stringify(event) + '\n\n').join(''), {
          headers: { 'content-type': 'text/event-stream', 'request-id': 'req_fixture' },
        }) : Response.json(answer, { headers: { 'request-id': 'req_fixture' } });
    },
  });
  for (const name of ['create', 'stream']) {
    const method = source.messages[name];
    source.messages[name] = function (...args) {
      assert.equal(this, source.messages);
      const result = Reflect.apply(method, this, args);
      handles.set(name, result);
      return result;
    };
  }
  return { client: wrap(source), sent, handles };
}

function sentBody(sent, stream) {
  const expected = structuredClone(body);
  expected.messages[2].content[0].content = compact;
  if (stream) expected.stream = true;
  assert.deepEqual(sent, [expected]);
  assert.equal(body.messages[2].content[0].content, original);
}

test('official Anthropic regular create retains the original APIPromise, response and protected content', async () => {
  const { client, sent, handles } = fixture();
  const result = client.messages.create(body);
  assert.equal(result, handles.get('create'));
  assert.equal(result.constructor.name, 'APIPromise');
  assert.equal((await result.asResponse()).headers.get('request-id'), 'req_fixture');
  assert.deepEqual((await result.withResponse()).data, answer);
  sentBody(sent, false);
});

test('official Anthropic stream create retains the original APIPromise and SSE iterator', async () => {
  const { client, sent, handles } = fixture();
  const result = client.messages.create({ ...body, stream: true });
  assert.equal(result, handles.get('create'));
  assert.equal(result.constructor.name, 'APIPromise');
  const stream = await result;
  assert.equal((await result.withResponse()).data, stream);
  assert.deepEqual(await Array.fromAsync(stream), events);
  sentBody(sent, true);
});

test('official Anthropic convenience stream returns the original MessageStream and sends once', async () => {
  const { client, sent, handles } = fixture();
  const result = client.messages.stream(body);
  assert.equal(result, handles.get('stream'));
  assert.equal(result.constructor.name, 'MessageStream');
  assert.equal((await result.finalMessage()).content[0].text, 'fixture ok');
  sentBody(sent, true);
});
