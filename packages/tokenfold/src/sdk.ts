import { native, type NativeSdkClient } from './native.js';
import { InvalidInputError } from './errors.js';
import { freeze, json, type JsonObject, type JsonValue } from './types.js';

type Mode = 'optimize' | 'observe' | 'passthrough';
type Fidelity = 'lossless' | 'reversible';
export type Protocol = 'openai_chat' | 'openai_responses' | 'anthropic_messages';
export const RETRIEVE_TOOL_NAME = 'tokenfold_retrieve';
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
}
export interface RequestOptions extends Omit<PrepareOptions, 'format'> { protocol: Protocol }
export interface RestoreOptions { query?: string }
export interface ClientOptions extends PrepareOptions {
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

interface ErrorData {
  code: string;
  class: string;
  message: string;
  retryable: boolean;
  receipt?: JsonObject;
}
function reply<T>(source: string): T {
  const value = JSON.parse(source) as T | { error: ErrorData };
  if (typeof value === 'object' && value !== null && 'error' in value) {
    const error = value.error as ErrorData;
    const ErrorType = errors.get(error.class) ?? TokenfoldError;
    throw new ErrorType(error.code, error.message, error.retryable, freeze(error.receipt));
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
  freeze(fields.receipt);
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

  constructor(options: ClientOptions = {}) {
    const { store = false, namespace, dataDir, ...defaults } = optionObject(options);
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
    const source = wire(value, 'not_json', true);
    const input = typeof value === 'string' ? `{"kind":"text","text":${source}}` : `{"kind":"json","value":${source}}`;
    const opts = JSON.stringify(nativeOptions(optionObject(options)));
    return decision(reply<Decision<string>>(await this.#client.prepareJson(`{"input":${input},"options":${opts}}`)));
  }

  async prepareRequest<B extends object>(body: B, options: RequestOptions): Promise<Decision<B>> {
    const request = wire(body);
    const { protocol, ...rest } = optionObject(options);
    const input = JSON.stringify({ request, protocol, options: nativeOptions(rest) });
    const fields = reply<Decision<string>>(await this.#client.prepareRequestJson(input));
    const output = fields.changed ? reuse(body, JSON.parse(fields.output)) as B : body;
    return decision({ ...fields, output });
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

  stats(): Stats { return freeze(reply<Stats>(this.#client.statsJson())); }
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
