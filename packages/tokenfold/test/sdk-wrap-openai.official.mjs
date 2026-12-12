// Runs only from the fresh packed install when the official tarball is supplied.
import net from 'node:net';
import { syncBuiltinESMExports } from 'node:module';
import dns from 'node:dns';
import http from 'node:http';
import https from 'node:https';
import http2 from 'node:http2';
import tls from 'node:tls';
import dgram from 'node:dgram';

let attempts = 0;
const blocked = () => {
  attempts++;
  throw Error('unexpected network entry point in injected SDK fixture');
};
globalThis.fetch = blocked;
net.Socket.prototype.connect = blocked;
net.connect = net.createConnection = tls.connect = http2.connect = dgram.createSocket = blocked;
http.request = http.get = https.request = https.get = blocked;
dns.lookup = dns.resolve = dns.promises.lookup = dns.promises.resolve = blocked;
syncBuiltinESMExports();
const unexpectedNetworkAttempts = () => attempts;

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test, { after } from 'node:test';
const [{ default: OpenAI }, { Tokenfold, prepare, wrap }] = await Promise.all([import('openai'), import('tokenfold')]);
assert.equal(JSON.parse(readFileSync(new URL('./node_modules/openai/package.json', import.meta.url), 'utf8')).version, '7.74.0');
after(() => assert.equal(unexpectedNetworkAttempts(), 0));
await prepare('prewarm', { model: 'gpt-4o' });

const key = 'synthetic-a46-fixture-do-not-use';
const model = 'gpt-4o';
const baseURL = 'https://openai-test.invalid/v1';
const original = '{ "records" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"records":[1,2,3,4,5]}';
const callId = 'call_fixture';
const chatPath = '/v1/chat/completions';
const responsesPath = '/v1/responses';
const replyHeaders = { 'x-request-id': 'req_fixture' };
const expectedModelText = 'synthetic model response';
const chatReply = { id: 'chatcmpl_fixture', object: 'chat.completion', model, created: 25,
  choices: [{ index: 0, finish_reason: 'stop', message: { role: 'assistant', content: expectedModelText } }] };
const chatChunk = { ...chatReply, object: 'chat.completion.chunk',
  choices: [{ index: 0, finish_reason: null, delta: { content: expectedModelText } }] };
const responsesReply = { id: 'resp_fixture', object: 'response', created_at: 25, model, status: 'completed',
  output: [{ id: 'msg_fixture', type: 'message', role: 'assistant', status: 'completed',
    content: [{ type: 'output_text', text: expectedModelText, annotations: [] }] }] };
const responseEvent = { type: 'response.output_text.delta', sequence_number: 1,
  item_id: 'msg_fixture', output_index: 0, content_index: 0, delta: expectedModelText };
const completedEvent = { type: 'response.completed', sequence_number: 2, response: responsesReply };

function chat() {
  return { model, messages: [
    { role: 'system', content: 'opaque instructions exactly as provided' },
    { role: 'user', content: 'Please look up a record' },
    { role: 'assistant', content: null, tool_calls: [{ id: callId, type: 'function',
      function: { name: 'lookup', arguments: '{"name":null}' } }] },
    { role: 'tool', tool_call_id: callId, content: original },
  ] };
}
function responses() {
  return { model, input: [
    { type: 'reasoning', id: 'rs_fixture', encrypted_content: 'opaque/signed+fixture==', summary: [] },
    { type: 'function_call', id: 'fc_fixture', call_id: callId, name: 'lookup', arguments: '{"name":null}' },
    { type: 'function_call_output', call_id: callId, output: original },
  ] };
}
const data = value => 'data: ' + JSON.stringify(value) + '\n\n';
const event = value => 'event: ' + value.type + '\n' + data(value);

function fixture(behavior) {
  const sent = [];
  const source = new OpenAI({ apiKey: key, baseURL, maxRetries: 0,
    fetch: async (url, init) => {
      const parsed = new URL(url);
      assert.equal(parsed.origin, 'https://openai-test.invalid');
      assert.ok([chatPath, responsesPath].includes(parsed.pathname));
      assert.equal(init.method, 'POST');
      assert.equal(new Headers(init.headers).get('authorization'), 'Bearer ' + key);
      const body = JSON.parse(init.body);
      sent.push({ raw: init.body, body, path: parsed.pathname, signal: init.signal });
      if (behavior) return behavior(sent.at(-1));
      return Response.json(parsed.pathname === chatPath ? chatReply : responsesReply, { headers: replyHeaders });
    },
  });
  return { source, sent };
}

function observeHandle(resource) {
  const method = resource.create;
  let handle;
  resource.create = function (...args) {
    assert.equal(this, resource);
    handle = Reflect.apply(method, this, args);
    return handle;
  };
  return () => handle;
}
function onlyToolTextChanged(sent, body, path) {
  assert.equal(sent.path, path);
  const wire = JSON.stringify(body);
  assert.ok(wire.includes(JSON.stringify(original)));
  assert.equal(sent.raw, wire.replace(JSON.stringify(original), JSON.stringify(compact)));
}

test('official buffered Chat returns its exact APIPromise, raw response and typed result', async () => {
  const { source, sent } = fixture();
  const handle = observeHandle(source.chat.completions);
  const client = wrap(source);
  const request = chat();
  const result = client.chat.completions.create(request);
  assert.equal(result, handle());
  assert.equal(result.constructor.name, 'APIPromise');
  assert.equal((await result.asResponse()).headers.get('x-request-id'), 'req_fixture');
  const payload = await result.withResponse();
  assert.equal(payload.request_id, 'req_fixture');
  assert.deepEqual(payload.data, chatReply);
  assert.equal(sent.length, 1);
  onlyToolTextChanged(sent[0], request, chatPath);
  assert.equal(request.messages.at(-1).content, original);
});

test('official buffered Responses preserves signed history and its exact APIPromise', async () => {
  const { source, sent } = fixture();
  const handle = observeHandle(source.responses);
  const client = wrap(source);
  const request = responses();
  const result = client.responses.create(request);
  assert.equal(result, handle());
  assert.equal(result.constructor.name, 'APIPromise');
  assert.equal((await result.asResponse()).headers.get('x-request-id'), 'req_fixture');
  assert.equal((await result.withResponse()).data.output_text, expectedModelText);
  assert.equal(sent.length, 1);
  onlyToolTextChanged(sent[0], request, responsesPath);
  assert.equal(request.input.at(-1).output, original);
});

test('official Chat SSE keeps the stream handle and cancels on early iterator close', { timeout: 5000 }, async () => {
  let cancelled = 0;
  const { source, sent } = fixture(() => new Response(new ReadableStream({
    start(controller) {
      controller.enqueue(new TextEncoder().encode(data(chatChunk)));
    },
    cancel() { cancelled++; },
  }), { headers: { ...replyHeaders, 'content-type': 'text/event-stream' } }));
  const handle = observeHandle(source.chat.completions);
  const request = { ...chat(), stream: true };
  const result = wrap(source).chat.completions.create(request);
  assert.equal(result, handle());
  const stream = await result;
  assert.equal((await result.withResponse()).data, stream);
  assert.equal(stream.constructor.name, 'Stream');
  for await (const chunk of stream) {
    assert.deepEqual(chunk, chatChunk);
    break;
  }
  assert.equal(stream.controller.signal.aborted, true);
  assert.equal(cancelled, 1);
  assert.equal(sent.length, 1);
  onlyToolTextChanged(sent[0], request, chatPath);
});

test('official Responses SSE keeps both the APIPromise and the native iterator', async () => {
  const { source, sent } = fixture(() => new Response(event(responseEvent) + event(completedEvent) + 'data: [DONE]\n\n',
    { headers: { ...replyHeaders, 'content-type': 'text/event-stream' } }));
  const handle = observeHandle(source.responses);
  const request = { ...responses(), stream: true };
  const result = wrap(source).responses.create(request);
  assert.equal(result, handle());
  const stream = await result;
  assert.equal((await result.withResponse()).data, stream);
  assert.equal(stream.constructor.name, 'Stream');
  assert.deepEqual(await Array.fromAsync(stream), [responseEvent, completedEvent]);
  assert.equal(sent.length, 1);
  onlyToolTextChanged(sent[0], request, responsesPath);
});

test('pre-aborted official Chat and Responses fail as native APIUserAbortError without a send', async () => {
  const { source, sent } = fixture();
  const wrapped = wrap(source);
  const controller = new AbortController();
  controller.abort(new Error('synthetic pre-abort'));
  await assert.rejects(wrapped.chat.completions.create(chat(), { signal: controller.signal }), OpenAI.APIUserAbortError);
  await assert.rejects(wrapped.responses.create(responses(), { signal: controller.signal }), OpenAI.APIUserAbortError);
  assert.deepEqual(sent, []);
});

test('native provider rejection is surfaced without fallback or a second send', async () => {
  const { source, sent } = fixture(() => Response.json({ error: {
    message: 'synthetic provider rejection', type: 'invalid_request_error', code: 'fixture_failure',
  } }, { status: 400, headers: replyHeaders }));
  await assert.rejects(wrap(source).chat.completions.create(chat()), error => {
    assert.ok(error instanceof OpenAI.BadRequestError);
    assert.equal(error.status, 400);
    assert.equal(error.requestID, 'req_fixture');
    assert.equal(error.code, 'fixture_failure');
    return true;
  });
  assert.equal(sent.length, 1);
});

test('closed Tokenfold client leaves the already wrapped official call untouched and sent once', async () => {
  const { source, sent } = fixture();
  const tf = new Tokenfold();
  const wrapped = tf.wrap(source);
  tf.close();
  const request = chat();
  assert.deepEqual(await wrapped.chat.completions.create(request), chatReply);
  assert.equal(sent.length, 1);
  assert.equal(sent[0].raw, JSON.stringify(request));
});
