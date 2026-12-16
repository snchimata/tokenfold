import './official-sdk-egress.mjs';
import assert from 'node:assert/strict';
import test from 'node:test';
import { createGateway, VERSION } from '@ai-sdk/gateway';
import { prepare, prepareRequest, wrap } from 'tokenfold';

await prepare('prewarm', { model: 'gpt-4o' });
assert.equal(VERSION, '4.0.154');
const target = 'https://no-network.invalid/v4/ai/language-model';
const outbound = [];
const sdk = createGateway({
  baseURL: 'https://no-network.invalid/v4/ai', apiKey: 'synthetic-not-a-credential',
  fetch: async (url, init) => {
    assert.equal(String(url), target);
    const headers = new Headers(init.headers);
    assert.equal(headers.get('ai-language-model-specification-version'), '4');
    assert.equal(headers.get('authorization'), 'Bearer synthetic-not-a-credential');
    const stream = headers.get('ai-language-model-streaming') === 'true';
    outbound.push({ stream, raw: init.body, parsed: JSON.parse(init.body) });
    if (stream) {
      const events = [
        { type: 'stream-start', warnings: [] },
        { type: 'text-start', id: 'text' },
        { type: 'text-delta', id: 'text', delta: 'fixture' },
        { type: 'text-end', id: 'text' },
        { type: 'finish', finishReason: { unified: 'stop', raw: 'stop' }, usage: { inputTokens: { total: 7 }, outputTokens: { total: 1 } } },
      ];
      return new Response(events.map(part => 'data: ' + JSON.stringify(part) + '\n\n').join(''), {
        headers: { 'content-type': 'text/event-stream' },
      });
    }
    return Response.json({
      content: [{ type: 'text', text: 'fixture' }],
      finishReason: { unified: 'stop', raw: 'stop' }, usage: { inputTokens: { total: 7 }, outputTokens: { total: 1 } }, warnings: [],
    });
  },
});
const model = sdk('fixture/offline');
const wrapped = wrap(model, { protocol: 'ai_sdk' });
const text = '{ "rows" : [ 1, 2, 3, 4, 5 ] }';
const compact = '{"rows":[1,2,3,4,5]}';
const body = {
  prompt: [
    { role: 'system', content: 'Synthetic pending', providerOptions: {
      anthropic: { cacheControl: { type: 'ephemeral' } },
    } },
    { role: 'assistant', content: [{
      type: 'reasoning', text: 'private synthetic content', providerOptions: { anthropic: { signature: 'keep/signature+/=' } },
    }] },
    { role: 'user', content: [{ type: 'file', mediaType: 'image/png', data: { type: 'data', data: 'aGk=' } }] },
    { role: 'assistant', content: [{ type: 'tool-call', toolCallId: 'call', toolName: 'lookup', input: { key: null } }] },
    { role: 'tool', content: [{ type: 'tool-result', toolCallId: 'call', toolName: 'lookup', output: { type: 'text', value: text } }] },
  ],
  tools: [{ type: 'function', name: 'lookup', inputSchema: { type: 'object' } }],
};
for (const stream of [false, true]) {
  test('named Gateway V4 serializes selected scalar text (' + (stream ? 'stream' : 'generate') + ')', async () => {
    const before = outbound.length;
    const method = stream ? 'doStream' : 'doGenerate';
    const baseline = await model[method](body);
    const edited = await wrapped[method](body);
    const [original, changed] = outbound.slice(before);
    assert.equal(outbound.length - before, 2);
    assert.equal(original.stream, stream);
    assert.equal(changed.stream, stream);
    assert.equal(changed.raw, original.raw.replace(JSON.stringify(text), JSON.stringify(compact)));
    assert.ok(Buffer.byteLength(changed.raw) < Buffer.byteLength(original.raw));
    assert.deepEqual(changed.parsed.prompt.slice(0, -1), original.parsed.prompt.slice(0, -1));
    assert.equal(body.prompt.at(-1).content[0].output.value, text);
    if (stream) {
      assert.deepEqual(await Array.fromAsync(baseline.stream), await Array.fromAsync(edited.stream));
    } else {
      assert.deepEqual(baseline.content, edited.content);
    }
  });
}
test('named Gateway preserves top-level provider options without planning', async () => {
  const preserved = { ...body, providerOptions: { gateway: { fallback: true } } };
  await wrapped.doGenerate(preserved);
  assert.equal(outbound.at(-1).parsed.prompt.at(-1).content[0].output.value, text);
  assert.deepEqual(outbound.at(-1).parsed.providerOptions, preserved.providerOptions);
});

test('pinned ai core passes through the wrapped V4 model in generateText', async () => {
  const { generateText } = await import('ai');
  const result = await generateText({ model: wrapped, maxRetries: 0, messages: [
    { role: 'user', content: 'offline fixture query' },
    body.prompt.at(-2), body.prompt.at(-1),
  ] });
  assert.equal(result.text, 'fixture');
  assert.equal(outbound.at(-1).parsed.prompt.at(-1).content[0].output.value, compact);
});

test('pinned ai streamText consumes the wrapped Gateway SSE without another send', async () => {
  const { streamText } = await import('ai');
  const before = outbound.length;
  const result = streamText({ model: wrapped, maxRetries: 0, messages: [
    { role: 'user', content: 'offline fixture query' },
    body.prompt.at(-2), body.prompt.at(-1),
  ] });
  assert.equal(await result.text, 'fixture');
  assert.equal(await result.finishReason, 'stop');
  assert.equal(outbound.length - before, 1);
  assert.equal(outbound.at(-1).stream, true);
  assert.equal(outbound.at(-1).parsed.prompt.at(-1).content[0].output.value, compact);
  assert.equal(body.prompt.at(-1).content[0].output.value, text);
});
for (const method of ['doGenerate','doStream']) {
  test('manual V4 exact injected transport '+method, async () => {
    const start = outbound.length;
    const d = await prepareRequest(body.prompt, {protocol:'ai_sdk'});
    assert.equal(d.changed,true);
    assert.equal(d.saved,null);
    assert.equal(outbound.length,start);
    const w = await wrapped[method](body);
    const m = await model[method]({...body,prompt:d.output});
    assert.equal(outbound.length,start+2);
    assert.equal(outbound[start].raw,outbound[start+1].raw);
    assert.equal(d.output.at(-1).content[0].output.value,compact);
    if(method==='doStream') assert.deepEqual(await Array.fromAsync(w.stream),await Array.fromAsync(m.stream));
    else assert.deepEqual(w.content,m.content);
  });
}
