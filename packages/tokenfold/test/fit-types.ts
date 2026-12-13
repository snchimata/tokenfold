import { doctor, prepare, prepareRequest, prepareRequestJson, restore, wrap, Tokenfold, type CounterHook, type Decision, type DoctorReport, type FormatHint, type JsonObject, type JsonValue, type ProtectHook, type ProtectionUnit, type SavedContext } from 'tokenfold';
import { count, detect, parseReport, type CompressionReport, type TokenCount } from 'tokenfold/lowlevel';

const text: Promise<Decision<string>> = prepare('text', { targetTokens: 20 });
const hint: FormatHint = 'code:rust';
const hinted: Promise<Decision<string>> = prepare('fn main() {}', { format: hint });
const data: Promise<Decision<string>> = prepare({ z: [1], a: true }, { representation: 'folded' });
const request = { model: 'gpt-4o', messages: [] as object[] };
const provider: Promise<Decision<typeof request>> = prepareRequest(request, { protocol: 'openai_chat' });
const raw: Promise<Decision<string>> = prepareRequestJson('{"contents":[]}', { protocol: 'gemini_generate' });
const protect: ProtectHook = (unit: ProtectionUnit) => {
  // @ts-expect-error hooks cannot mutate the unit
  unit.size = 42;
  // @ts-expect-error native paths are private
  void unit.path;
  return unit.role === 'tool' && unit.tool === 'lookup' && unit.kind === 'json_text';
};
new Tokenfold({ protect }).prepareRequest(request, { protocol: 'openai_chat', protect });
prepareRequestJson('{}', { protocol: 'gemini_generate', protect });
// @ts-expect-error protection decisions must be synchronous
prepareRequest(request, { protocol: 'openai_chat', protect: async () => true });
// @ts-expect-error raw preparation currently requires explicit Gemini
prepareRequestJson('{"contents":[]}', { protocol: 'openai_chat' });
// @ts-expect-error raw preparation never accepts lossy options
prepareRequestJson('{"contents":[]}', { protocol: 'gemini_generate', fidelity: 'lossy' });
void raw;
declare const openAI: { responses: { create(body: { model: string }): Promise<string> & { asResponse(): Promise<Response> } } };
const nativeResponse: Promise<Response> = wrap(openAI).responses.create({ model: 'gpt-4o' }).asResponse();
wrap(openAI, { protect });
declare const anthropic: { messages: {
  create(body: { stream: true }): Promise<AsyncIterable<string>> & { asResponse(): Promise<Response> };
  create(body: { stream?: false }): Promise<{ id: string }> & { asResponse(): Promise<Response> };
  stream(body: { model: string }): { finalMessage(): Promise<{ id: string }> };
} };
const wrappedAnthropic = wrap(anthropic, { protocol: 'anthropic_messages' });
const anthropicStream: Promise<AsyncIterable<string>> = wrappedAnthropic.messages.create({ stream: true });
const anthropicMessage: Promise<{ id: string }> = wrappedAnthropic.messages.create({});
const anthropicFinal: Promise<{ id: string }> = wrappedAnthropic.messages.stream({ model: 'claude' }).finalMessage();
void [anthropicStream, anthropicMessage, anthropicFinal];
declare const aiGatewayV4: { specificationVersion: 'v4'; provider: string;
  doGenerate(options: { prompt: object[] }): PromiseLike<{ content: string[] }>;
  doStream(options: { prompt: object[] }): PromiseLike<{ stream: ReadableStream<string> }>;
};
const wrappedGateway = wrap(aiGatewayV4, { protocol: 'ai_sdk' });
const gatewayGenerated: PromiseLike<{ content: string[] }> = wrappedGateway.doGenerate({ prompt: [] });
const gatewayStreamed: PromiseLike<{ stream: ReadableStream<string> }> = wrappedGateway.doStream({ prompt: [] });
prepareRequest([], { protocol: 'ai_sdk' });
// @ts-expect-error manual AI SDK input is a prompt, not model call options
prepareRequest({ prompt: [] }, { protocol: 'ai_sdk' });
// @ts-expect-error no full-prompt target from a wrapper projection
prepareRequest([], { protocol: 'ai_sdk', targetTokens: 100 });
void [gatewayGenerated, gatewayStreamed];
// @ts-expect-error Gemini wrappers are not exposed
wrap(openAI, { protocol: 'gemini_generate' });
const counter: CounterHook = async input => [input.payload.length, 'exact'];
const client = new Tokenfold({ counter, fidelity: 'lossy', allowUnrecoverable: true });
const historicCalls: number | undefined = new Tokenfold({ ledger: true }).stats({ since: '24h' }).ledger?.recorded_calls;
const savedCost: number | null = client.stats().saved_cost;
const ledgerCostBasis: 'estimated' | null | undefined = client.stats().ledger?.saved_cost_basis;
// @ts-expect-error SDK ledger durations use the CLI-style string shorthand
client.stats({ since: 24 });
const local: Promise<DoctorReport> = doctor();
const clientLocal: Promise<DoctorReport> = client.doctor();
const configured: Tokenfold = Tokenfold.fromConfig('tokenfold.toml', { targetTokens: 20 });
const saved: Promise<SavedContext> = client.save({ task: [1] }, { key: 'next', ttl: 30 });
const loaded: Promise<JsonValue> = client.load('next');
const keys: Promise<string[]> = client.keys();
const deleted: Promise<boolean> = client.delete('next');
// @ts-expect-error save only accepts JSON values
client.save({ val: 1n });
const precise: Promise<Decision<typeof request>> = client.prepareRequest(request, {
  protocol: 'openai_chat', signal: new AbortController().signal,
  policy: { compressSystem: true, minUnitTokens: 20, reserveOutputTokens: 4096 },
});
const restored: Promise<string> = restore('text');
const providerRestored: Promise<string> = restore('{"input":[]}', { protocol: 'openai_responses' });
const label: string = detect(Uint8Array.of(0, 255));
const tokens: Promise<TokenCount> = count('text', { encoding: 'cl100k_base' });
declare const receipt: CompressionReport;
const digest = receipt.feature_digest;
// @ts-expect-error text preparation never yields a typed provider request
const wrong: Promise<Decision<JsonObject>> = prepare('text');
// @ts-expect-error unsupported representation
prepare({}, { representation: 'xml' });
// @ts-expect-error raw provider body required
prepareRequest('text', { protocol: 'openai_chat' });
// @ts-expect-error accounting views are immutable
client.stats().calls = 0;
void [text, hinted, data, provider, precise, label, restored, tokens, digest, wrong, parseReport, configured, local, clientLocal, saved, loaded, keys, deleted, nativeResponse, historicCalls];
