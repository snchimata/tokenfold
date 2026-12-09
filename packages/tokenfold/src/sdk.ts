import { randomUUID } from 'node:crypto';
import { addAbortListener } from 'node:events';
import { types as nodeTypes } from 'node:util';
import { native, type NativeSdkClient } from './native.js';
import { InvalidInputError } from './errors.js';
import { freeze, json, type JsonObject, type JsonValue } from './types.js';

type Mode = 'optimize' | 'observe' | 'passthrough';
type Fidelity = 'lossless' | 'reversible';
export type Protocol = 'openai_chat' | 'openai_responses' | 'anthropic_messages';
export const RETRIEVE_TOOL_NAME = 'tokenfold_retrieve';
export type ReceiptHook = (receipt: JsonObject & { readonly request_id: string }) => void;
export interface Policy {
  deadlineMs?: number;
  keepRatio?: number;
  frozenPrefixMessages?: number;
}
export interface PrepareOptions {
  mode?: Mode;
  fidelity?: Fidelity;
  representation?: 'json' | 'folded';
  targetTokens?: number;
  requireTarget?: boolean;
  compressors?: readonly string[];
  disable?: readonly string[];
  policy?: Policy;
  format?: 'auto' | 'json' | 'text';
  onReceipt?: ReceiptHook | null;
  signal?: AbortSignal;
}
export interface RequestOptions extends Omit<PrepareOptions, 'format'> { protocol: Protocol }
export interface RestoreOptions { query?: string }
export interface ClientOptions extends Omit<PrepareOptions, 'signal'> {
  store?: boolean;
  namespace?: string;
  dataDir?: string;
}
export interface Decision<T> {
  readonly output: T;
  readonly kind: string;
  readonly mode: Mode;
  readonly fidelity: Fidelity;
  readonly changed: boolean;
  readonly reason: string | null;
  readonly tokens_before: number | null;
  readonly tokens_after: number | null;
  readonly saved: number | null;
  readonly would_save: number | null;
  readonly exact: boolean;
  readonly budget_status: 'met' | 'unmet' | 'unknown' | null;
  readonly receipt: JsonObject;
}
export interface Stats {
  readonly calls: number;
  readonly changed: number;
  readonly tokens_before: number;
  readonly tokens_after: number;
  readonly saved: number;
  readonly would_save: number;
  readonly exact_calls: number;
  readonly by_kind: Readonly<Record<string, number>>;
  readonly by_tool: Readonly<Record<string, number>>;
  readonly skips: Readonly<Record<string, number>>;
  readonly retrieval: Readonly<{ hit: number; miss: number; expired: number }>;
  readonly hook_errors: number;
}

export class TokenfoldError extends Error {
  constructor(readonly code: string, message: string, readonly retryable = false,
              readonly receipt?: JsonObject) {
    super(message);
    this.name = new.target.name;
  }
}
export class InputError extends TokenfoldError {}
export class RefusedError extends TokenfoldError {}
export class BudgetError extends TokenfoldError {}
export class UnavailableError extends TokenfoldError {}
export class MissingError extends TokenfoldError {}
const errors = new Map([
  ['input_error', InputError], ['refused_error', RefusedError], ['budget_error', BudgetError],
  ['unavailable_error', UnavailableError], ['missing_error', MissingError],
]);
const signalAborted = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted')!.get!;
const signalReason = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'reason')!.get!;
const throwIfAborted = AbortSignal.prototype.throwIfAborted;

interface ErrorData {
  code: string;
  class: string;
  message: string;
  retryable: boolean;
  receipt?: JsonObject;
}
function reply<T>(source: string, notify?: (receipt: JsonObject) => JsonObject, signal?: AbortSignal): T {
  const value = JSON.parse(source) as T | { error: ErrorData };
  if (typeof value === 'object' && value !== null && 'error' in value) {
    const error = value.error as ErrorData;
    if (error.code === 'cancelled' && signal) throwIfAborted.call(signal);
    const ErrorType = errors.get(error.class) ?? TokenfoldError;
    const receipt = error.receipt && notify ? notify(error.receipt) : freeze(error.receipt);
    throw new ErrorType(error.code, error.message, error.retryable, receipt);
  }
  return value as T;
}
function wire(value: unknown, code = 'not_json', pathErrors = false): string {
  try { return json(value, pathErrors); }
  catch (error) {
    if (pathErrors && error instanceof InvalidInputError) throw new InputError(code, error.message);
    throw new InputError(code, code === 'not_json' ? 'invalid JSON input' : 'invalid SDK options');
  }
}
function optionObject(value: unknown): Record<string, unknown> {
  const snapshot: unknown = JSON.parse(wire(value, 'bad_option'));
  if (snapshot === null || typeof snapshot !== 'object' || Array.isArray(snapshot)) {
    throw new InputError('bad_option', 'invalid SDK options');
  }
  return snapshot as Record<string, unknown>;
}
function splitOptions(value: PrepareOptions, inherited: ReceiptHook | null = null, allowSignal = true) {
  if (nodeTypes.isProxy(value)) throw new InputError('bad_option', 'invalid SDK options');
  const hookSlot = value && Object.getOwnPropertyDescriptor(value, 'onReceipt');
  const signalSlot = value && Object.getOwnPropertyDescriptor(value, 'signal');
  if (!hookSlot && !signalSlot) return { options: optionObject(value), hook: inherited, signal: undefined };
  if (hookSlot && (!hookSlot.enumerable || !('value' in hookSlot) ||
      (hookSlot.value !== null && typeof hookSlot.value !== 'function'))) {
    throw new InputError('bad_option', 'onReceipt must be a callable or null');
  }
  const signal = signalSlot?.value as AbortSignal | undefined;
  if (signalSlot) {
    try {
      if (!allowSignal || !signalSlot.enumerable || !('value' in signalSlot) || nodeTypes.isProxy(signal)) throw Error();
      if (signal !== undefined) signalAborted.call(signal); // Reject forged prototypes without running getters.
    } catch { throw new InputError('bad_option', 'signal must be a call-level AbortSignal'); }
  }
  const descriptors = Object.getOwnPropertyDescriptors(value);
  delete descriptors.onReceipt;
  delete descriptors.signal;
  const options = optionObject(Object.create(Object.getPrototypeOf(value), descriptors));
  const hook = hookSlot ? hookSlot.value as ReceiptHook | null : inherited;
  return { options, hook, signal };
}
function rename(options: Record<string, unknown>, names: Record<string, string>) {
  return Object.fromEntries(Object.entries(options).map(([key, value]) => {
    if (Object.hasOwn(names, key)) {
      const next = names[key]!;
      if (Object.hasOwn(options, next)) throw new InputError('bad_option', 'duplicate SDK option');
      return [next, value];
    }
    return [key, value];
  }));
}
function nativeOptions(options: Record<string, unknown>) {
  if (Object.hasOwn(options, 'policy')) {
    options.policy = rename(optionObject(options.policy), {
      deadlineMs: 'deadline_ms', keepRatio: 'keep_ratio', frozenPrefixMessages: 'frozen_prefix_messages',
    });
  }
  return rename(options, { targetTokens: 'target_tokens', requireTarget: 'require_target' });
}

function reuse(original: unknown, output: unknown): unknown {
  if (Object.is(original, output)) return original;
  if (!original || !output || typeof original !== 'object' || typeof output !== 'object' ||
      Array.isArray(original) !== Array.isArray(output)) return output;
  const result = output as Record<string, unknown>;
  const keys = Object.keys(result);
  let same = keys.length === Object.keys(original).length;
  for (const key of keys) {
    const slot = Object.getOwnPropertyDescriptor(original, key);
    if (!slot || !('value' in slot)) { same = false; continue; }
    result[key] = reuse(slot.value, result[key]);
    same &&= Object.is(result[key], slot.value);
  }
  if (same) return original;
  if (Object.getPrototypeOf(original) === null) Object.setPrototypeOf(result, null);
  return result;
}

function decision<T>(fields: Decision<T>): Decision<T> {
  if (!Object.isFrozen(fields.receipt)) freeze(fields.receipt);
  Object.defineProperty(fields, 'toString', { value: () => {
    const { changed, exact, fidelity, kind, reason, tokens_before: before, tokens_after: after } = fields;
    const count = before === null || after === null ? 'unknown local token count' :
      `${changed ? `${before} -> ${after}` : after} local tokens (${exact ? 'exact' : 'estimated'})`;
    return `${kind}: ${count}, ${changed ? fidelity : `unchanged (${reason ?? 'kept'})`}`;
  } });
  // Freezing the output graph would also freeze untouched caller-owned objects.
  return Object.freeze(fields);
}

export class Tokenfold {
  readonly #client: NativeSdkClient;
  readonly #onReceipt: ReceiptHook | null;
  #hookErrors = 0;

  constructor(options: ClientOptions = {}) {
    const { options: { store = false, namespace, dataDir, ...defaults }, hook } = splitOptions(options, null, false);
    this.#onReceipt = hook;
    const config = JSON.stringify({ store, namespace, data_dir: dataDir, defaults: nativeOptions(defaults) });
    const Client = native()._SdkClient;
    try { this.#client = new Client(config); }
    catch (err) {
      // The native constructor returns a code, not prose.
      if (err instanceof Error && err.message === 'needs_store') {
        throw new UnavailableError('needs_store', 'this operation needs a store');
      }
      throw new InputError('bad_option', 'invalid SDK client options');
    }
  }

  async prepare(value: JsonValue, options: PrepareOptions = {}): Promise<Decision<string>> {
    const { options: settings, hook, signal } = splitOptions(options, this.#onReceipt);
    if (signal) throwIfAborted.call(signal);
    const source = wire(value, 'not_json', true);
    const input = typeof value === 'string' ? `{"kind":"text","text":${source}}` : `{"kind":"json","value":${source}}`;
    const opts = JSON.stringify(nativeOptions(settings));
    return decision(await this.#prepare('prepareJson', `{"input":${input},"options":${opts}}`, hook, signal));
  }

  async prepareRequest<B extends object>(body: B, options: RequestOptions): Promise<Decision<B>> {
    const { options: { protocol, ...rest }, hook, signal } = splitOptions(options, this.#onReceipt);
    if (signal) throwIfAborted.call(signal);
    const request = wire(body);
    const input = JSON.stringify({ request, protocol, options: nativeOptions(rest) });
    const fields = await this.#prepare('prepareRequestJson', input, hook, signal);
    const output = fields.changed ? reuse(body, JSON.parse(fields.output)) as B : body;
    return decision({ ...fields, output });
  }

  async #prepare(method: 'prepareJson' | 'prepareRequestJson', wire: string, hook: ReceiptHook | null,
                 signal?: AbortSignal): Promise<Decision<string>> {
    if (!signal) return this.#completedReply(await this.#client[method](wire), hook);
    throwIfAborted.call(signal);
    const cancel = new (native().NativeCancellation)();
    const stopped = Promise.withResolvers<never>();
    const subscription = addAbortListener(signal, () => {
      if (cancel.cancelPreparation()) stopped.reject(signalReason.call(signal));
    });
    try {
      // Only native can say that cancellation won before an irreversible publication.
      const result = await Promise.race([this.#client[method](wire, cancel), stopped.promise]);
      return this.#completedReply(result, hook, signal);
    } finally { subscription[Symbol.dispose](); }
  }

  #completedReply(wire: string, hook: ReceiptHook | null, signal?: AbortSignal): Decision<string> {
    if (!hook) return reply<Decision<string>>(wire, undefined, signal);
    const notify = (receipt: JsonObject) => {
      let snapshot = receipt;
      const failed = () => { this.#hookErrors++; };
      try {
        const request_id = typeof receipt.request_id === 'string' && receipt.request_id || randomUUID();
        const correlated = freeze({ ...receipt, request_id });
        snapshot = correlated;
        const result = hook(correlated) as unknown;
        if (nodeTypes.isPromise(result)) Promise.prototype.then.call(result, undefined, failed);
      } catch { failed(); }
      return snapshot;
    };
    const result = reply<Decision<string>>(wire, notify, signal);
    return { ...result, receipt: notify(result.receipt) };
  }

  async restore(textOrRef: string, options: RestoreOptions = {}): Promise<string> {
    const query = optionObject(options);
    if (Object.keys(query).some(key => key !== 'query')) {
      throw new InputError('bad_option', 'invalid restore options');
    }
    const result = await this.#client.restoreJson(wire({ text: textOrRef, ...query }));
    return reply<{ output: string }>(result).output;
  }

  retrieveTool(protocol: Protocol): JsonObject { return retrieveTool(protocol); }

  stats(): Stats { return freeze({ ...reply<Stats>(this.#client.statsJson()), hook_errors: this.#hookErrors }); }
  close(): void { this.#client.close(); }
}

let defaultClient: Tokenfold | undefined;
function root(): Tokenfold { return defaultClient ??= new Tokenfold(); }

export async function prepare(value: JsonValue, options?: PrepareOptions): Promise<Decision<string>> {
  return root().prepare(value, options);
}
export async function prepareRequest<B extends object>(body: B, options: RequestOptions): Promise<Decision<B>> {
  return root().prepareRequest(body, options);
}
export async function restore(textOrRef: string, options?: RestoreOptions): Promise<string> {
  return root().restore(textOrRef, options);
}
export function retrieveTool(protocol: Protocol): JsonObject {
  const tool = typeof protocol === 'string' ? native()._sdkRetrieveToolJson(protocol) : null;
  if (tool == null) throw new InputError('bad_option', 'unsupported retrieval tool protocol');
  return JSON.parse(tool) as JsonObject;
}
export function stats(): Stats { return root().stats(); }
