import { types } from 'node:util';

export type OpenAIProtocol = 'openai_chat' | 'openai_responses';
type Patch = { path: string; text: string };
type Plan = (protocol: OpenAIProtocol, request: string) => readonly Patch[];
const INLINE_BYTES = 32 * 1024;
const MAX_ARRAY_ITEMS = 1024;
const MAX_OBJECT_SLOTS = 256;
const MAX_EXTRA_ARRAY_SLOTS = 8;
const signalAborted = Object.getOwnPropertyDescriptor(AbortSignal.prototype, 'aborted')!.get!;

function plain(value: unknown): value is object {
  if (!value || typeof value !== 'object' || types.isProxy(value) || Object.hasOwn(value, 'toJSON')) return false;
  const prototype = Object.getPrototypeOf(value);
  return prototype === Object.prototype || prototype === null;
}
function array(value: unknown): value is unknown[] {
  return Array.isArray(value) && !types.isProxy(value) && !Object.hasOwn(value, 'toJSON') &&
    Object.getPrototypeOf(value) === Array.prototype;
}
function field(object: object, key: string): unknown {
  const slot = Object.getOwnPropertyDescriptor(object, key);
  if (!slot) return undefined;
  if (!slot.enumerable || !('value' in slot)) throw Error();
  return slot.value;
}

/** Only send selector fields and eligible tool text across the native boundary. */
function project(body: object, protocol: OpenAIProtocol) {
  let left = INLINE_BYTES;
  const spend = (n: number) => { left -= n; if (left < 0) throw Error(); };
  const text = new Map<string, string>();
  const scalar = (value: unknown) => {
    if (typeof value === 'string') { spend(value.length + 2); return value; }
    if (value === undefined || value === null) return value;
    throw Error();
  };
  const fields = (value: object, ...keys: string[]) => {
    spend(keys.length * 2);
    return Object.fromEntries(keys.map(key => [key, scalar(field(value, key))]));
  };
  const list = (value: unknown, path: string, map: (item: object, path: string) => object) => {
    if (!array(value) || value.length > MAX_ARRAY_ITEMS) throw Error();
    spend(value.length * 2);
    return Array.from({ length: value.length }, (_, index) => {
      const item = field(value, String(index));
      if (!plain(item)) throw Error();
      return map(item, `${path}/${index}`);
    });
  };
  const leaf = (value: unknown, path: string) => {
    if (typeof value !== 'string') throw Error();
    text.set(path, value);
    return scalar(value);
  };
  const parts = (value: unknown, path: string, type: string): unknown =>
    typeof value === 'string' ? leaf(value, path) : list(value, path, (part, prefix) => {
      const shape = fields(part, 'type');
      if (Object.hasOwn(part, 'prompt_cache_breakpoint')) {
        return { ...shape, prompt_cache_breakpoint: null };
      }
      return shape.type === type ? { ...shape, text: leaf(field(part, 'text'), `${prefix}/text`) } : shape;
    });

  const conversation = field(body, 'conversation');
  const head = {
    ...fields(body, 'model', 'previous_response_id'),
    ...(conversation === undefined ? {} : {
      conversation: plain(conversation) ? fields(conversation, 'id') : scalar(conversation),
    }),
  };
  const skeleton = protocol === 'openai_chat' ? {
    ...head,
    messages: list(field(body, 'messages'), '/messages', (item, path) => {
      const shape = fields(item, 'role', 'tool_call_id');
      if (shape.role === 'tool') return { ...shape, content: parts(field(item, 'content'), `${path}/content`, 'text') };
      if (shape.role !== 'assistant') return shape;
      const calls = field(item, 'tool_calls');
      const audio = field(item, 'audio');
      return {
        ...shape,
        ...(audio !== undefined && audio !== null ? { audio: {} } : {}),
        ...(calls === undefined ? {} : { tool_calls: list(calls, `${path}/tool_calls`, call => {
          const fn = field(call, 'function');
          return { ...fields(call, 'id', 'type'), function: plain(fn) ? fields(fn, 'name') : undefined };
        }) }),
      };
    }),
  } : {
    ...head,
    input: list(field(body, 'input'), '/input', (item, path) => {
      const shape = fields(item, 'type', 'role', 'call_id', 'name', 'namespace', 'status');
      if (shape.type === 'function_call_output' || shape.type === 'custom_tool_call_output') {
        return { ...shape, output: parts(field(item, 'output'), `${path}/output`, 'input_text') };
      }
      return shape.type === 'custom_tool_call' && typeof field(item, 'input') === 'string'
        ? { ...shape, input: '' } : shape;
    }),
  };
  const request = JSON.stringify(skeleton);
  if (Buffer.byteLength(request) > INLINE_BYTES) throw Error();
  return { request, text };
}

function checkCopyWidths(body: object, paths: Iterable<string>) {
  const checked = new WeakSet<object>();
  for (const path of paths) {
    let value: unknown = body;
    for (const key of path.slice(1).split('/')) {
      if (!array(value) && !plain(value)) throw Error();
      if (!checked.has(value)) {
        const node = value;
        const limit = array(node) ? node.length + 1 + MAX_EXTRA_ARRAY_SLOTS : MAX_OBJECT_SLOTS;
        // Enumerating names is unavoidable; don't materialize a wide descriptor copy.
        const keys = Reflect.ownKeys(node);
        if (keys.length > limit || keys.some(key => !('value' in Object.getOwnPropertyDescriptor(node, key)!))) {
          throw Error();
        }
        checked.add(node);
      }
      value = field(value, key);
    }
  }
}

type Edit = { children: Map<string, Edit>; patch?: readonly [string, string] };
const edit = (): Edit => ({ children: new Map() });

function apply(body: object, patches: readonly Patch[], text: Map<string, string>): unknown {
  if (!patches.length) return body;
  const root = edit();
  for (const { path, text: replacement } of patches) {
    const expected = text.get(path);
    if (expected === undefined || typeof replacement !== 'string') throw Error();
    let node = root;
    for (const key of path.slice(1).split('/')) {
      if (!node.children.has(key)) node.children.set(key, edit());
      node = node.children.get(key)!;
    }
    if (node.patch) throw Error();
    node.patch = [expected, replacement];
  }
  const copy = (value: unknown, branch: Edit): unknown => {
    if (branch.patch) {
      if (value !== branch.patch[0]) throw Error();
      return branch.patch[1];
    }
    if (!plain(value) && !array(value)) throw Error();
    const slots = Object.getOwnPropertyDescriptors(value);
    for (const [key, child] of branch.children) slots[key] = { ...slots[key], value: copy(field(value, key), child) };
    return Object.defineProperties(array(value) ? [] : Object.create(Object.getPrototypeOf(value)), slots);
  };
  return copy(body, root);
}

function object(value: unknown): value is object {
  return value !== null && typeof value === 'object' && !types.isProxy(value);
}
function methodSlot(value: object, key: string): unknown {
  for (let candidate: object | null = value; candidate !== null; candidate = Object.getPrototypeOf(candidate)) {
    if (types.isProxy(candidate)) return;
    const slot = Object.getOwnPropertyDescriptor(candidate, key);
    if (slot) return slot.value;
  }
}
function fixed(target: object, key: PropertyKey): boolean {
  const own = Object.getOwnPropertyDescriptor(target, key);
  return own?.configurable === false && 'value' in own && !own.writable;
}
function overlay<T extends object>(target: T, entries: Record<string, unknown>): T {
  if (Object.keys(entries).some(key => fixed(target, key))) throw Error();
  return new Proxy(target, { get(original, key) {
    if (typeof key === 'string' && Object.hasOwn(entries, key)) return entries[key];
    const value: unknown = Reflect.get(original, key, original);
    return typeof value === 'function' && key !== 'constructor' && !fixed(original, key) ? value.bind(original) : value;
  } });
}

/** Returns undefined for non-OpenAI shapes; does not patch the caller's client. */
export function openAIWrapper<T extends object>(client: T, plan: Plan, only?: OpenAIProtocol): T | undefined {
  if (!object(client)) return;
  function intercept(resource: unknown, protocol: OpenAIProtocol) {
    if (!object(resource)) return;
    const method = methodSlot(resource, 'create');
    if (typeof method !== 'function') return;
    return overlay(resource, { create: function (...args: unknown[]) {
      if (process.env.TOKENFOLD_SDK_OFF !== '1' && args.length <= 2 && plain(args[0]) &&
          !Object.hasOwn(Object.prototype, 'toJSON') && !Object.hasOwn(Array.prototype, 'toJSON')) {
        try {
          const options = args[1];
          if (options === undefined || (plain(options) && !Object.hasOwn(options, 'body'))) {
            const signal = plain(options) ? field(options, 'signal') : undefined;
            if (signal === undefined || !signalAborted.call(signal)) {
              const { request, text } = project(args[0], protocol);
              if (text.size) {
                checkCopyWidths(args[0], text.keys());
                args[0] = apply(args[0], plan(protocol, request), text);
              }
            }
          }
        } catch { /* If projection or preparation is unavailable, forward the original call. */ }
      }
      // Never await the provider or replace its APIPromise / stream with a standard Promise.
      return Reflect.apply(method, resource, args);
    } });
  }
  const entries: Record<string, unknown> = {};
  if (only !== 'openai_responses') {
    const chat = methodSlot(client, 'chat');
    const completions = object(chat) && intercept(methodSlot(chat, 'completions'), 'openai_chat');
    if (completions && object(chat)) entries.chat = overlay(chat, { completions });
  }
  if (only !== 'openai_chat') {
    const responses = intercept(methodSlot(client, 'responses'), 'openai_responses');
    if (responses) entries.responses = responses;
  }
  return Object.keys(entries).length ? overlay(client, entries) : undefined;
}
