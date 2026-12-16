import { randomUUID } from 'node:crypto';
import { channel } from 'node:diagnostics_channel';
import { addAbortListener } from 'node:events';
import { lstat, open } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { types as nodeTypes } from 'node:util';
import { native, type NativeCancellation, type NativeSdkClient } from './native.js';
import { InvalidInputError } from './errors.js';
import { gatewayProjection, providerWrapper, type WrapperProtocol } from './provider-wrapper.js';
import { freeze, hasOpaqueToolBrand, json, JsonBudgetExceeded, tokenCount, type AccountingScope, type CountBasis, type JsonLimits, type JsonObject, type JsonValue, type TokenCount } from './types.js';

type Mode = 'optimize' | 'observe' | 'passthrough';
type Fidelity = 'lossless' | 'reversible' | 'lossy';
type FrameProtocol = 'openai_chat' | 'openai_responses' | 'anthropic_messages';
export type Protocol = FrameProtocol | 'gemini_generate';
export const RETRIEVE_TOOL_NAME = 'tokenfold_retrieve';
export type ReceiptHook = (receipt: JsonObject & { readonly request_id: string }) => void;
export interface CountInput {
  readonly payload: string;
  readonly scope: AccountingScope;
  readonly purpose: 'original' | 'candidate';
}
type CountReply = readonly [number | null, CountBasis];
export type CounterHook = ((input: CountInput) => CountReply | Promise<CountReply>) & { readonly id?: string };
export interface ProtectionUnit {
  readonly role: string;
  readonly tool: string | null;
  readonly kind: string;
  /** UTF-8 bytes. No request content is exposed. */
  readonly size: number;
}
/** Return true to exclude the unit. False cannot override another protection. */
export type ProtectHook = (unit: ProtectionUnit) => boolean;
type CountAction = { action: 'done' } | (CountInput & { action: 'count'; candidate_id: number });
interface CountedReply { wire: string; hookErrors: number }
export interface DoctorCheck {
  readonly status: 'ok' | 'failed' | 'warning' | 'not_run';
  readonly reason?: string;
}
export interface DoctorReport {
  readonly native_version: string;
  readonly platform: { readonly os: string; readonly arch: string };
  readonly runtime: { readonly name: 'node'; readonly version: string };
  readonly provider_sdks: Readonly<Partial<Record<'openai' | 'anthropic', string>>>;
  readonly sdk_off: boolean;
  readonly checks: Readonly<Record<string, DoctorCheck>>;
}

async function doctorPackageVersion(name: 'openai' | '@anthropic-ai/sdk'): Promise<string | undefined> {
  try {
    // Optional, exported package metadata only; never load provider code or search for manifests.
    const path = createRequire(import.meta.url).resolve(`${name}/package.json`);
    const metadata = await lstat(path);
    if (!metadata.isFile() || metadata.size > 16 * 1024) return;
    const file = await open(path, 'r');
    try {
      const buffer = Buffer.alloc(metadata.size + 1);
      const { bytesRead } = await file.read(buffer, 0, buffer.length, 0);
      if (bytesRead !== metadata.size) return;
      const document: unknown = JSON.parse(buffer.toString('utf8', 0, bytesRead));
      if (typeof document !== 'object' || document === null) return;
      if (Object.getOwnPropertyDescriptor(document, 'name')?.value !== name) return;
      const version: unknown = Object.getOwnPropertyDescriptor(document, 'version')?.value;
      return typeof version === 'string' && version.length <= 64 ? version : undefined;
    } finally { await file.close(); }
  } catch { return undefined; }
}

export interface Policy {
  deadlineMs?: number;
  /** Reserves output headroom in direct prepareRequest calls only. */
  reserveOutputTokens?: number;
  keepRatio?: number;
  frozenPrefixMessages?: number;
  /** Keeps tool results in the newest user-led turns lossless. Defaults to zero. */
  protectRecentTurns?: number;
  /** Additional matched tool names whose result batches stay unchanged. */
  excludeTools?: readonly string[];
  /** Protect matched code and ambiguous file reads from pruning. Defaults to true. */
  protectReads?: boolean;
  /** Reversible provider preparation only: offload superseded complete file reads. */
  readLifecycle?: boolean;
  /** Only changes eligible earlier user text in prepareRequest. */
  compressUserMessages?: boolean;
  /** Only changes eligible system text in prepareRequest. */
  compressSystem?: boolean;
  minUnitTokens?: number;
  minLossyTokens?: number;
  minItems?: number;
  shellLossyMinChars?: number;
}
export type FormatHint = 'auto' | 'text' | 'json' | 'json_messages' | 'search' | 'build_log' |
  'diff' | 'html' | 'table' | 'config' | 'prose' | 'git_status' | 'binary' |
  `code:${'rust' | 'python' | 'javascript' | 'typescript' | 'shell' | 'go' | 'c' | 'cpp' | 'java' | 'csharp' | 'unknown'}`;
export interface PrepareOptions {
  mode?: Mode;
  fidelity?: Fidelity;
  allowUnrecoverable?: boolean;
  representation?: 'json' | 'folded';
  targetTokens?: number;
  requireTarget?: boolean;
  compressors?: readonly string[];
  disable?: readonly string[];
  preservePatterns?: readonly string[];
  model?: string | null;
  policy?: Policy;
  format?: FormatHint;
  query?: string | null;
  onReceipt?: ReceiptHook | null;
  counter?: CounterHook | null;
  signal?: AbortSignal;
}
export interface RequestOptions extends Omit<PrepareOptions, 'format' | 'query'> {
  protocol: Protocol;
  protect?: ProtectHook;
}
export interface RawRequestOptions extends Pick<RequestOptions, 'mode' | 'model' | 'targetTokens' |
  'requireTarget' | 'onReceipt' | 'counter' | 'signal' | 'protect'> {
  protocol: 'gemini_generate';
  policy?: Pick<Policy, 'deadlineMs' | 'frozenPrefixMessages' | 'minUnitTokens'>;
}
export interface WrapOptions {
  protect?: ProtectHook;
  /** ai_sdk must be explicit and supports only Vercel AI Gateway LanguageModelV4. */
  protocol?: WrapperProtocol;
  mode?: Mode;
  disable?: readonly string[];
  compressors?: readonly string[];
  policy?: Pick<Policy, 'deadlineMs' | 'frozenPrefixMessages' | 'minUnitTokens' | 'excludeTools' | 'protectReads'>;
}
export type GatewayPromptOptions = WrapOptions & { protocol: 'ai_sdk' };
type ProviderOptions<B> = RequestOptions | (B extends readonly unknown[] ? GatewayPromptOptions : never);
export interface SaveOptions {
  readonly key?: string;
  readonly ttl?: number;
}

export interface SavedContext {
  readonly key: string;
  readonly output: string;
}

export interface RestoreOptions {
  query?: string | null;
  /** Expand line-block references in a complete serialized provider request. */
  protocol?: FrameProtocol;
}
export interface ClientOptions extends Omit<PrepareOptions, 'signal'> {
  protect?: ProtectHook;
  store?: boolean;
  ledger?: boolean;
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
export interface StatsOptions { since?: string }
export interface LedgerStats {
  readonly window: string | null;
  readonly recorded_calls: number;
  readonly changed: number;
  readonly observed_calls: number;
  readonly tokens_before: number;
  readonly tokens_after: number;
  readonly saved: number;
  readonly would_save: number;
  readonly exact_calls: number;
  /** Estimated USD for applied input-token savings, or null when not fully priced. */
  readonly saved_cost: number | null;
  readonly saved_cost_basis: 'estimated' | null;
}
export interface Stats {
  readonly calls: number;
  readonly changed: number;
  readonly tokens_before: number;
  readonly tokens_after: number;
  readonly saved: number;
  readonly would_save: number;
  readonly exact_calls: number;
  /** Estimated USD for applied input-token savings, or null when not fully priced. */
  readonly saved_cost: number | null;
  readonly saved_cost_basis: 'estimated' | null;
  readonly by_kind: Readonly<Record<string, number>>;
  readonly by_tool: Readonly<Record<string, number>>;
  readonly skips: Readonly<Record<string, number>>;
  readonly retrieval: Readonly<{ hit: number; miss: number; expired: number }>;
  readonly hook_errors: number;
  readonly unwrapped_calls: number;
  readonly ledger?: LedgerStats;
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
const skipDiagnostic = channel('tokenfold:sdk:skip');
// Match only terminal SDK reason codes, never receipt messages or paths.
const diagnosticSkips = new Set([
  'already_compact', 'analysis_intent', 'candidate_reverted', 'count_unavailable',
  'counter_growth', 'counter_unverified', 'deadline', 'env_off', 'invalid_json',
  'model_limits_unknown', 'no_eligible_result', 'no_retrieve_tool', 'no_supported_units',
  'no_verified_savings', 'not_json', 'output_reserve_exhausted', 'passthrough',
  'protected_rows', 'recent_turn', 'restore_limit', 'retrieval_probe_unavailable',
  'retrieval_replay', 'retrieve_loop_guard', 'retrieve_tool_overhead', 'secret_detected',
  'store_unavailable', 'stored_original', 'target_already_met', 'unchanged', 'unit_rejected',
  'unsafe_number', 'unsupported_protocol', 'workflow_tag',
]);

function publishPreparationSkips(fields: Decision<unknown>): void {
  if (!skipDiagnostic.hasSubscribers) return;
  const data = (owner: unknown, key: string): unknown => {
    if (!owner || typeof owner !== 'object') return undefined;
    const descriptor = Object.getOwnPropertyDescriptor(owner, key);
    return descriptor && Object.hasOwn(descriptor, 'value') ? descriptor.value : undefined;
  };
  const reasons = new Set<string>();
  const collect = (code: unknown) => {
    if (typeof code === 'string' && diagnosticSkips.has(code)) reasons.add(code);
  };
  collect(data(fields, 'reason'));
  const receipt = data(fields, 'receipt');
  collect(data(data(receipt, 'bypass'), 'reason'));
  const units = data(receipt, 'units');
  if (Array.isArray(units)) for (const unit of units) collect(data(unit, 'skip_reason'));
  for (const code of reasons) skipDiagnostic.publish(Object.freeze({ reason: code }));
}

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
function wire(value: unknown, code = 'not_json', pathErrors = false, limits?: JsonLimits): string {
  try { return json(value, pathErrors, limits); }
  catch (error) {
    if (error instanceof JsonBudgetExceeded) throw new RefusedError('too_large', 'handoff input exceeds the byte limit');
    if (pathErrors && error instanceof InvalidInputError) throw new InputError(code, error.message);
    throw new InputError(code, code === 'not_json' ? 'invalid JSON input' : 'invalid SDK options');
  }
}
function optionObject(value: unknown, limits?: JsonLimits): Record<string, unknown> {
  const snapshot: unknown = JSON.parse(wire(value, 'bad_option', false, limits));
  if (snapshot === null || typeof snapshot !== 'object' || Array.isArray(snapshot)) {
    throw new InputError('bad_option', 'invalid SDK options');
  }
  return snapshot as Record<string, unknown>;
}
function splitProtection<T extends { protect?: ProtectHook }>(value: T): [T, ProtectHook | undefined] {
  if (nodeTypes.isProxy(value)) throw new InputError('bad_option', 'invalid SDK options');
  const slot = value && Object.getOwnPropertyDescriptor(value, 'protect');
  if (!slot) return [value, undefined];
  if (!slot.enumerable || !('value' in slot) || typeof slot.value !== 'function') {
    throw new InputError('bad_option', 'protect must be a callable');
  }
  const descriptors = Object.getOwnPropertyDescriptors(value);
  delete descriptors.protect;
  return [Object.create(Object.getPrototypeOf(value), descriptors), slot.value];
}
function splitOptions(value: PrepareOptions, inherited: ReceiptHook | null = null,
                      inheritedCounter: CounterHook | null = null, allowSignal = true) {
  if (nodeTypes.isProxy(value)) throw new InputError('bad_option', 'invalid SDK options');
  const hookSlot = value && Object.getOwnPropertyDescriptor(value, 'onReceipt');
  const signalSlot = value && Object.getOwnPropertyDescriptor(value, 'signal');
  const counterSlot = value && Object.getOwnPropertyDescriptor(value, 'counter');
  if (!hookSlot && !signalSlot && !counterSlot) {
    return { options: optionObject(value), hook: inherited, counter: inheritedCounter, signal: undefined };
  }
  if (hookSlot && (!hookSlot.enumerable || !('value' in hookSlot) ||
      (hookSlot.value !== null && typeof hookSlot.value !== 'function'))) {
    throw new InputError('bad_option', 'onReceipt must be a callable or null');
  }
  if (counterSlot && (!counterSlot.enumerable || !('value' in counterSlot) ||
      (counterSlot.value !== null && typeof counterSlot.value !== 'function'))) {
    throw new InputError('bad_option', 'counter must be a callable or null');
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
  delete descriptors.counter;
  const options = optionObject(Object.create(Object.getPrototypeOf(value), descriptors));
  const hook = hookSlot ? hookSlot.value as ReceiptHook | null : inherited;
  const counter = counterSlot ? counterSlot.value as CounterHook | null : inheritedCounter;
  return { options, hook, counter, signal };
}

function counterIdentity(counter: CounterHook): string {
  try {
    const id = counter.id ?? (counter.name || 'anonymous');
    if (typeof id === 'string' && id.isWellFormed()) return id;
  } catch { /* Hook properties are user code. */ }
  throw new InputError('bad_option', 'invalid counter id');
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
      excludeTools: 'exclude_tools', protectReads: 'protect_reads', readLifecycle: 'read_lifecycle',
      protectRecentTurns: 'protect_recent_turns',
      reserveOutputTokens: 'reserve_output_tokens',
      compressUserMessages: 'compress_user_messages', compressSystem: 'compress_system',
      minUnitTokens: 'min_unit_tokens', minLossyTokens: 'min_lossy_tokens', minItems: 'min_items',
      shellLossyMinChars: 'shell_lossy_min_chars',
    });
  }
  return rename(options, {
    targetTokens: 'target_tokens', requireTarget: 'require_target', preservePatterns: 'preserve_patterns',
    allowUnrecoverable: 'allow_unrecoverable',
  });
}

function plainRecord(value: unknown): value is object {
  if (!value || typeof value !== 'object' || nodeTypes.isProxy(value) || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}
function plainArray(value: unknown): value is unknown[] {
  if (nodeTypes.isProxy(value) || !Array.isArray(value) || Object.getPrototypeOf(value) !== Array.prototype) return false;
  // Bound the scan by actual own properties, not a sparse array's declared length.
  const keys = Object.keys(value);
  return keys.length === value.length && keys.every((key, index) => key === String(index));
}
function ownValue(value: object, key: string): unknown {
  const descriptor = Object.getOwnPropertyDescriptor(value, key);
  return descriptor?.enumerable && 'value' in descriptor ? descriptor.value : undefined;
}
function replaceSlots(value: object, edits: ReadonlyArray<readonly [string | number, unknown]>): object {
  const descriptors = Object.getOwnPropertyDescriptors(value);
  for (const [key, replacement] of edits) {
    descriptors[key] = { ...descriptors[key], value: replacement };
  }
  return Object.defineProperties(Array.isArray(value) ? [] : Object.create(Object.getPrototypeOf(value)), descriptors);
}
function replaceSlot(value: object, key: string, replacement: unknown): object {
  return replaceSlots(value, [[key, replacement]]);
}
function opaqueToolValue(value: unknown): boolean {
  if (typeof value === 'bigint' || (typeof value === 'number' &&
      (!Number.isFinite(value) || (Number.isInteger(value) && !Number.isSafeInteger(value))))) return true;
  // These brands do not use properties, prototypes, or coercion on the opaque leaf.
  return value !== null && typeof value === 'object' && !nodeTypes.isProxy(value) && hasOpaqueToolBrand(value);
}
const MAX_OPAQUE_SLOTS = 16;
function opaqueTextPart(parts: unknown, remaining: number, kind = 'text'): { content: object | null; indices: (number | null)[] } | undefined {
  const overCap = () => new InputError('not_json', 'too many opaque tool text slots');
  if (!plainArray(parts)) {
    if (!opaqueToolValue(parts)) return;
    if (remaining === 0) throw overCap();
    return { content: null, indices: [null] };
  }
  const edits: Array<[number, object]> = [];
  for (let index = 0; index < parts.length; index++) {
    const part = ownValue(parts, String(index));
    if (!plainRecord(part) || ownValue(part, 'type') !== kind) continue;
    if (opaqueToolValue(ownValue(part, 'text'))) {
      if (edits.length === remaining) throw overCap();
      edits.push([index, replaceSlot(part, 'text', null)]);
    }
  }
  if (edits.length) return { content: replaceSlots(parts, edits), indices: edits.map(([index]) => index) };
}
type OpaquePartPath = [number, number | null] | [number, number, number | null];
function opaqueToolPart(body: object, protocol: FrameProtocol): { request: string; paths: OpaquePartPath[] } | undefined {
  if (!plainRecord(body)) return;
  const responses = protocol === 'openai_responses';
  const itemKey = responses ? 'input' : 'messages';
  const contentKey = responses ? 'output' : 'content';
  const items = ownValue(body, itemKey);
  if (!plainArray(items)) return;
  const paths: OpaquePartPath[] = [];
  const itemEdits: Array<[number, object]> = [];
  const claim = (index: number, indices: (number | null)[], result?: number) => {
    for (const part of indices) paths.push(result === undefined ? [index, part] : [index, result, part]);
  };
  if (responses) {
    for (let i = 0; i < items.length; i++) {
      const item = ownValue(items, String(i));
      if (!plainRecord(item)) continue;
      const kind = ownValue(item, 'type');
      if (kind !== 'function_call_output' && kind !== 'custom_tool_call_output') continue;
      const part = opaqueTextPart(ownValue(item, 'output'), MAX_OPAQUE_SLOTS - paths.length, 'input_text');
      if (part) {
        claim(i, part.indices);
        itemEdits.push([i, replaceSlot(item, contentKey, part.content)]);
      }
    }
  } else {
    const anthropic = protocol === 'anthropic_messages';
    const role = anthropic ? 'user' : 'tool';
    for (let i = 0; i < items.length; i++) {
      const message = ownValue(items, String(i));
      if (!plainRecord(message) || ownValue(message, 'role') !== role) continue;
      const content = ownValue(message, 'content');
      if (!anthropic) {
        const part = opaqueTextPart(content, MAX_OPAQUE_SLOTS - paths.length);
        if (part) {
          claim(i, part.indices);
          itemEdits.push([i, replaceSlot(message, contentKey, part.content)]);
        }
        continue;
      }
      if (!plainArray(content)) continue;
      const results: Array<[number, object]> = [];
      for (let j = 0; j < content.length; j++) {
        const result = ownValue(content, String(j));
        if (!plainRecord(result) || ownValue(result, 'type') !== 'tool_result') continue;
        const part = opaqueTextPart(ownValue(result, 'content'), MAX_OPAQUE_SLOTS - paths.length);
        if (part) {
          claim(i, part.indices, j);
          results.push([j, replaceSlot(result, 'content', part.content)]);
        }
      }
      if (results.length) itemEdits.push([i, replaceSlot(message, contentKey, replaceSlots(content, results))]);
    }
  }
  if (!paths.length) return;
  const projected = replaceSlot(body, itemKey, replaceSlots(items, itemEdits));
  // Preserve descriptors and reject any unsupported value outside the declared tool text slots.
  try { return { request: wire(projected, 'not_json', true), paths }; }
  catch { return; }
}

// Protection callbacks may mutate caller-owned objects or install accessors.
function unchangedSinceHook(body: object, source: string) {
  try { return wire(body) === source; } catch { return false; }
}

function reuse(original: unknown, output: unknown): unknown {
  if (Object.is(original, output) || (output === 0 && Object.is(original, -0))) return original;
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
  Object.freeze(fields);
  publishPreparationSkips(fields);
  return fields;
}

// Lower bounds on JSON encoding prevent shared host objects from expanding unboundedly.
const RAW_REQUEST_BYTES = 8 * 1024 * 1024;
const HANDOFF_VALUE_LIMIT = { maxUnits: 1024 * 1024, preserveNegativeZero: true } as const;
const HANDOFF_OPTIONS_LIMIT = { maxUnits: 1024 } as const;

export class Tokenfold {
  readonly #client: NativeSdkClient;
  readonly #onReceipt: ReceiptHook | null;
  readonly #counter: CounterHook | null;
  readonly #protect: ProtectHook | undefined;
  #hookErrors = 0;

  /** Opt in to CLI config discovery or load an explicitly named TOML file. */
  static fromConfig(path: string | null = null, options: ClientOptions = {}): Tokenfold {
    return new Tokenfold(options, path);
  }

  constructor(options: ClientOptions = {}, configPath?: string | null) {
    if (configPath !== undefined && configPath !== null &&
        (typeof configPath !== 'string' || !configPath || !configPath.isWellFormed())) {
      throw new InputError('bad_option', 'invalid SDK config path');
    }
    const [settings, protect] = splitProtection(options);
    const { options: { store = false, ledger = false, namespace, dataDir, ...defaults }, hook, counter } = splitOptions(settings, null, null, false);
    this.#protect = protect;
    this.#onReceipt = hook;
    this.#counter = counter;
    const config = JSON.stringify({ store, ledger, namespace, data_dir: dataDir, config_path: configPath,
      defaults: nativeOptions(defaults) });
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
    const { options: settings, hook, counter, signal } = splitOptions(options, this.#onReceipt, this.#counter);
    if (signal) throwIfAborted.call(signal);
    const source = wire(value, 'not_json', true);
    const input = typeof value === 'string' ? `{"kind":"text","text":${source}}` : `{"kind":"json","value":${source}}`;
    const opts = JSON.stringify(nativeOptions(settings));
    return decision(await this.#prepare('prepareJson', `{"input":${input},"options":${opts}}`, hook, counter, signal));
  }

  async prepareRequest<B extends object>(body: B, options: ProviderOptions<B>): Promise<Decision<B>> {
    const [settings, protect] = splitProtection(options);
    const { options: { protocol, ...rest }, hook, counter, signal } = splitOptions(settings, this.#onReceipt, this.#counter);
    if (signal) throwIfAborted.call(signal);
    if (protocol === 'ai_sdk') {
      if (counter || hook) throw new InputError('bad_option', 'AI SDK prompts do not support count or receipt hooks');
      const options = this.#wrapperSettings(rest);
      const source = wire(body);
      let projection;
      try { projection = gatewayProjection({ prompt: JSON.parse(source) }); }
      catch { throw new InputError('bad_input', 'expected a Gateway V4 prompt ending in paired text tool results'); }
      const input = JSON.stringify({ protocol: 'anthropic_messages', request: projection.request, options });
      const plan = this.#protectedWire(input, protect, true, false, signal);
      const { patches, reason, receipt } = reply<{
        patches: { path: string; text: string }[]; reason: string | null; receipt: JsonObject;
      }>(this.#client.prepareWrapperJson(plan));
      const { prompt } = projection.patch(patches) as { prompt: B };
      const original = (protect || this.#protect) && !unchangedSinceHook(body, source) ? undefined : body;
      // The native receipt accounts for the wrapper skeleton, not the caller's whole prompt.
      return decision({ output: reuse(original, prompt) as B, kind: 'ai_sdk', mode: receipt.mode as Mode,
        fidelity: 'lossless', changed: patches.length > 0, reason, receipt, tokens_before: null,
        tokens_after: null, saved: null, would_save: null, exact: false, budget_status: null });
    }
    let request: string;
    let opaque: OpaquePartPath[] | undefined;
    try { request = wire(body); }
    catch (error) {
      if (protocol !== 'openai_chat' && protocol !== 'anthropic_messages' && protocol !== 'openai_responses') throw error;
      const projected = opaqueToolPart(body, protocol);
      if (!projected) throw error;
      ({ request, paths: opaque } = projected);
    }
    const single = opaque?.length === 1 ? opaque[0] : undefined;
    const input = JSON.stringify({ request, protocol, options: nativeOptions(rest),
      opaque_chat_part: protocol === 'openai_chat' ? single : undefined,
      opaque_anthropic_part: protocol === 'anthropic_messages' ? single : undefined,
      opaque_responses_part: protocol === 'openai_responses' ? single : undefined,
      opaque_tool_slots: opaque && opaque.length > 1 ? opaque : undefined });
    const plan = opaque ? input : this.#protectedWire(input, protect, false, !!counter, signal);
    const fields = await this.#prepare('prepareRequestJson', plan, hook, opaque ? null : counter, signal);
    const original = !opaque && (protect || this.#protect) && !unchangedSinceHook(body, request)
      ? JSON.parse(request) : body;
    const output = !opaque && fields.changed ? reuse(original, JSON.parse(fields.output)) as B : original;
    return decision({ ...fields, output });
  }

  /** Prepare already serialized Gemini JSON without reserializing its contents. */
  async prepareRequestJson(request: string, options: RawRequestOptions): Promise<Decision<string>> {
    const [settings, protect] = splitProtection(options);
    const { options: { protocol, ...rest }, hook, counter, signal } = splitOptions(settings, this.#onReceipt, this.#counter);
    if (protocol !== 'gemini_generate' ||
        Object.keys(rest).some(key => !['mode', 'model', 'targetTokens', 'requireTarget', 'policy'].includes(key)) ||
        (rest.policy !== undefined && Object.keys(optionObject(rest.policy)).some(key =>
          !['deadlineMs', 'frozenPrefixMessages', 'minUnitTokens'].includes(key)))) {
      throw new InputError('bad_option', 'unsupported raw request option');
    }
    if (signal) throwIfAborted.call(signal);
    if (typeof request !== 'string') throw new InputError('not_json', 'expected raw JSON text');
    if (request.length > RAW_REQUEST_BYTES || Buffer.byteLength(request) > RAW_REQUEST_BYTES) {
      throw new RefusedError('too_large', 'raw request exceeds the UTF-8 byte limit');
    }
    if (!request.isWellFormed()) throw new InputError('not_json', 'invalid Unicode in raw JSON text');
    const nativeSettings = { ...nativeOptions(rest), fidelity: 'lossless', representation: 'json', allow_unrecoverable: false };
    const input = JSON.stringify({ request, protocol, options: nativeSettings });
    const plan = this.#protectedWire(input, protect, false, !!counter, signal);
    return decision(await this.#prepare('prepareRequestJson', plan, hook, counter, signal));
  }

  #wrapperSettings(settings: Record<string, unknown>) {
    if (Object.keys(settings).some(key => !['mode', 'policy', 'disable', 'compressors'].includes(key)) ||
        (settings.policy !== undefined && Object.keys(optionObject(settings.policy)).some(key =>
          !['deadlineMs', 'frozenPrefixMessages', 'minUnitTokens', 'excludeTools', 'protectReads'].includes(key)))) {
      throw new InputError('bad_option', 'unsupported provider wrapper option');
    }
    const nativeSettings = { ...nativeOptions(settings), fidelity: 'lossless', representation: 'json', allow_unrecoverable: false };
    reply(this.#client.validateWrapperOptionsJson(JSON.stringify({ options: nativeSettings })));
    return nativeSettings;
  }

  /** Prepare eligible OpenAI, Anthropic, or Vercel AI Gateway V4 tool results before the original provider call. */
  wrap<T extends object>(client: T, options: WrapOptions = {}): T {
    if (this.#counter || this.#onReceipt) {
      throw new InputError('bad_option', 'Provider wrapper does not support counter or receipt hooks; use prepareRequest');
    }
    const [rest, protect] = splitProtection(options);
    const { protocol, ...settings } = optionObject(rest, HANDOFF_OPTIONS_LIMIT);
    if (protocol !== undefined && protocol !== 'openai_chat' && protocol !== 'openai_responses' && protocol !== 'anthropic_messages' &&
        protocol !== 'ai_sdk') {
      throw new InputError('bad_option', 'unsupported provider wrapper option');
    }
    const nativeSettings = this.#wrapperSettings(settings);
    let wrapped: T | undefined;
    try {
      wrapped = providerWrapper(client, (route, request) => {
        const input = JSON.stringify({ protocol: route, request, options: nativeSettings });
        const { patches } = reply<{ patches: Array<{ path: string; text: string }> }>(
          this.#client.prepareWrapperJson(this.#protectedWire(input, protect, true, false)));
        return patches;
      }, protocol);
    } catch { /* The original client must never be changed for unsupported shapes. */ }
    if (wrapped === undefined) throw new InputError('unknown_client',
      'expected OpenAI chat.completions.create, responses.create, Anthropic messages.create, or explicit Vercel AI Gateway LanguageModelV4 (ai_sdk)');
    return wrapped;
  }

  #protectedWire(input: string, protect: ProtectHook | undefined, wrapper: boolean, stepped: boolean,
                 signal?: AbortSignal): string {
    if (!this.#protect && !protect) return input;
    const { units } = reply<{ units: (ProtectionUnit & { path: string })[] }>(
      this.#client.protectionUnitsJson(input, wrapper, stepped));
    const allowed: string[] = [];
    for (const { role, tool, kind, size, path } of units) {
      const view = Object.freeze({ role, tool, kind, size });
      let excluded = false;
      for (const hook of [this.#protect, protect]) {
        if (!hook) continue;
        try {
          const result: unknown = hook(view);
          if (nodeTypes.isPromise(result)) Promise.prototype.then.call(result, undefined, () => {});
          if (typeof result !== 'boolean') throw Error();
          excluded = result;
        } catch {
          if (signal) throwIfAborted.call(signal);
          throw new InputError('bad_option', 'protect must return a boolean synchronously');
        }
        if (signal) throwIfAborted.call(signal);
        if (excluded) break;
      }
      if (!excluded) allowed.push(path);
    }
    // Always plan against the pre-hook request and policy.
    const call = JSON.parse(input);
    call.options.policy = { ...call.options.policy, allowed_unit_paths: allowed };
    return JSON.stringify(call);
  }

  async #prepare(method: 'prepareJson' | 'prepareRequestJson', wire: string, hook: ReceiptHook | null,
                 counter: CounterHook | null, signal?: AbortSignal): Promise<Decision<string>> {
    const run = (cancel?: NativeCancellation) => counter
      ? this.#countedPrepare(wire, method === 'prepareRequestJson', counter, cancel, signal)
      : this.#client[method](wire, cancel);
    const complete = (result: string | CountedReply) => {
      if (typeof result === 'string') return this.#completedReply(result, hook, signal);
      this.#hookErrors += result.hookErrors;
      return this.#completedReply(result.wire, hook, signal);
    };
    if (!signal) return complete(await run());
    throwIfAborted.call(signal);
    const cancel = new (native().NativeCancellation)();
    const stopped = Promise.withResolvers<never>();
    const subscription = addAbortListener(signal, () => {
      if (cancel.cancelPreparation()) stopped.reject(signalReason.call(signal));
    });
    try {
      // Only native can say that cancellation won before an irreversible publication.
      const result = await Promise.race([run(cancel), stopped.promise]);
      return complete(result);
    } finally { subscription[Symbol.dispose](); }
  }

  async #countedPrepare(wire: string, request: boolean, counter: CounterHook, cancel?: NativeCancellation,
                        signal?: AbortSignal): Promise<CountedReply> {
    const counter_id = counterIdentity(counter);
    if (signal) throwIfAborted.call(signal);
    const session = await this.#client.beginPrepare(wire, counter_id, request).catch(() => {
      throw new InputError('bad_option', 'invalid counter id');
    });
    if (signal) throwIfAborted.call(signal);
    let action = JSON.parse(await session.action()) as CountAction;
    let hookErrors = 0;
    while (action.action === 'count') {
      if (signal) throwIfAborted.call(signal);
      let count: TokenCount;
      try {
        if (counterIdentity(counter) !== counter_id) throw Error();
        if (signal) throwIfAborted.call(signal);
        const raw = await counter(Object.freeze({ payload: action.payload, scope: action.scope, purpose: action.purpose }));
        if (signal) throwIfAborted.call(signal);
        if (!Array.isArray(raw) || nodeTypes.isProxy(raw) || raw.length !== 2 || counterIdentity(counter) !== counter_id) {
          throw Error();
        }
        count = tokenCount({ tokens: raw[0], basis: raw[1] });
      } catch {
        if (signal) throwIfAborted.call(signal);
        hookErrors++;
        count = { tokens: null, basis: 'unavailable' };
      }
      if (signal) throwIfAborted.call(signal);
      action = JSON.parse(await session.step(JSON.stringify({ candidate_id: action.candidate_id, counter_id, ...count }))) as CountAction;
    }
    if (signal) throwIfAborted.call(signal);
    return { wire: await session.finish(cancel), hookErrors };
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
    const params = optionObject(options);
    if (Object.keys(params).some(key => key !== 'query' && key !== 'protocol')) {
      throw new InputError('bad_option', 'invalid restore options');
    }
    const result = await this.#client.restoreJson(wire({ text: textOrRef, ...params }));
    return reply<{ output: string }>(result).output;
  }

  /** Save a local value and return its handoff key and compact text. */
  async save(value: JsonValue, options: SaveOptions = {}): Promise<SavedContext> {
    const source = wire(value, 'not_json', true, HANDOFF_VALUE_LIMIT);
    const params = optionObject(options, HANDOFF_OPTIONS_LIMIT);
    if (Object.keys(params).some(key => key !== 'key' && key !== 'ttl')) {
      throw new InputError('bad_option', 'invalid save options');
    }
    const header = JSON.stringify({ op: 'save', ...params });
    return reply<SavedContext>(await this.#client.handoffJson(`${header.slice(0, -1)},"value":${source}}`));
  }

  /** Return the original value; throws MissingError for an absent or expired key. */
  async load(key: string): Promise<JsonValue> {
    return reply<{ value: JsonValue }>(await this.#client.handoffJson(wire({ op: 'load', key }, 'bad_option', false, HANDOFF_OPTIONS_LIMIT))).value;
  }

  /** List the live handoff keys in this client's namespace. */
  async keys(): Promise<string[]> {
    return reply<{ keys: string[] }>(await this.#client.handoffJson('{"op":"keys"}')).keys;
  }

  /** Remove the original; return false when its key is absent. */
  async delete(key: string): Promise<boolean> {
    return reply<{ deleted: boolean }>(await this.#client.handoffJson(wire({ op: 'delete', key }, 'bad_option', false, HANDOFF_OPTIONS_LIMIT))).deleted;
  }

  retrieveTool(protocol: FrameProtocol): JsonObject { return retrieveTool(protocol); }

  stats(options: StatsOptions = {}): Stats {
    const { since, ...extra } = optionObject(options, { maxUnits: 512 });
    if (Object.keys(extra).length || (since !== undefined && (typeof since !== 'string' || since.length > 256))) {
      throw new InputError('bad_option', 'invalid SDK ledger window');
    }
    return freeze({ ...reply<Stats>(this.#client.statsJson(since)), hook_errors: this.#hookErrors, unwrapped_calls: 0 });
  }
  async doctor(): Promise<DoctorReport> {
    const [openai, anthropic] = await Promise.all([
      doctorPackageVersion('openai'), doctorPackageVersion('@anthropic-ai/sdk'),
    ]);
    const provider_sdks = { ...(openai === undefined ? {} : { openai }),
      ...(anthropic === undefined ? {} : { anthropic }) };
    const facts = wire({ runtime: { name: 'node', version: process.versions.node }, provider_sdks }, 'bad_option');
    return freeze(JSON.parse(await this.#client.doctorJson(facts)) as DoctorReport);
  }
  close(): void { this.#client.close(); }
}

let defaultClient: Tokenfold | undefined;
function root(): Tokenfold { return defaultClient ??= new Tokenfold(); }

export async function prepare(value: JsonValue, options?: PrepareOptions): Promise<Decision<string>> {
  return root().prepare(value, options);
}
export async function prepareRequest<B extends object>(body: B, options: ProviderOptions<B>): Promise<Decision<B>> {
  return root().prepareRequest(body, options);
}
export async function prepareRequestJson(request: string, options: RawRequestOptions): Promise<Decision<string>> {
  return root().prepareRequestJson(request, options);
}
export function wrap<T extends object>(client: T, options?: WrapOptions): T {
  return root().wrap(client, options);
}
export async function restore(textOrRef: string, options?: RestoreOptions): Promise<string> {
  return root().restore(textOrRef, options);
}
export function retrieveTool(protocol: FrameProtocol): JsonObject {
  const tool = typeof protocol === 'string' ? native()._sdkRetrieveToolJson(protocol) : null;
  if (tool == null) throw new InputError('bad_option', 'unsupported retrieval tool protocol');
  return JSON.parse(tool) as JsonObject;
}
export function stats(options?: StatsOptions): Stats { return root().stats(options); }
export async function doctor(): Promise<DoctorReport> { return root().doctor(); }
