import { types } from 'node:util';

type NativeWrapperProtocol = 'openai_chat' | 'openai_responses' | 'anthropic_messages';
export type WrapperProtocol = NativeWrapperProtocol | 'ai_sdk';
type Patch = { path: string; text: string };
type Plan = (protocol: NativeWrapperProtocol, request: string) => readonly Patch[];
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
function project(body: object, protocol: NativeWrapperProtocol) {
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
  const list = (value: unknown, path: string, map: (item: object, path: string, index: number) => object) => {
    if (!array(value) || value.length > MAX_ARRAY_ITEMS) throw Error();
    spend(value.length * 2);
    return Array.from({ length: value.length }, (_, index) => {
      const item = field(value, String(index));
      if (!plain(item)) throw Error();
      return map(item, `${path}/${index}`, index);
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
  const anthropic = () => {
    // Automatic cache placement (or an opaque marker) may freeze the latest tool result.
    if (Object.hasOwn(body, 'cache_control')) throw Error();
    const messages = field(body, 'messages');
    if (!array(messages)) throw Error();
    const latest = messages.length - 1;
    return list(messages, '/messages', (message, path, index) => {
      const shape = fields(message, 'role');
      const assistant = index === latest - 1 && shape.role === 'assistant';
      const user = index === latest && shape.role === 'user';
      if (!assistant && !user) return shape;
      if (user && Object.hasOwn(message, 'cache_control')) throw Error();
      const content = field(message, 'content');
      if (!array(content)) return shape;
      const guard = (block: object) => {
        if (Object.hasOwn(block, 'cache_control') || Object.hasOwn(block, 'signature')) throw Error();
      };
      return { ...shape, content: list(content, `${path}/content`, (block, prefix) => {
        if (user) guard(block);
        const { type } = fields(block, 'type');
        if (assistant && type === 'tool_use') return { type, ...fields(block, 'id', 'name') };
        if (!user || type !== 'tool_result') return { type };
        const error = field(block, 'is_error');
        if (error !== undefined && error !== false) throw Error();
        const value = field(block, 'content');
        const resultPath = `${prefix}/content`;
        return {
          type, ...fields(block, 'tool_use_id'), is_error: error,
          content: typeof value === 'string' ? leaf(value, resultPath) : list(value, resultPath, (part, slot) => {
            guard(part);
            const { type } = fields(part, 'type');
            return type === 'text' ? { type, text: leaf(field(part, 'text'), `${slot}/text`) } : { type };
          }),
        };
      }) };
    });
  };
  const skeleton = protocol === 'anthropic_messages' ? { ...head, messages: anthropic() } :
    protocol === 'openai_chat' ? {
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

function gatewayProjection(body: object) {
  const shape = (value: unknown, ...keys: string[]) => {
    if (!plain(value) || Reflect.ownKeys(value).some(key => typeof key !== 'string' || !keys.includes(key)) ||
        field(value, 'providerOptions') !== undefined) throw Error();
    return value;
  };
  shape(body, 'prompt', 'maxOutputTokens', 'temperature', 'stopSequences', 'topP', 'topK', 'presencePenalty',
    'frequencyPenalty', 'responseFormat', 'seed', 'tools', 'toolChoice', 'includeRawChunks', 'abortSignal',
    'headers', 'reasoning', 'providerOptions');
  const rows = (value: unknown) => {
    if (!array(value) || value.length > MAX_ARRAY_ITEMS ||
        Reflect.ownKeys(value).length !== value.length + 1) throw Error();
    return value;
  };
  const definitions = field(body, 'tools');
  if (definitions !== undefined) {
    const tools = rows(definitions);
    for (let i = 0; i < tools.length; i++) {
      const tool = shape(field(tools, String(i)), 'type', 'name', 'description', 'inputSchema', 'inputExamples',
        'strict', 'providerOptions');
      if (field(tool, 'type') !== 'function') throw Error();
    }
  }

  const prompt = rows(field(body, 'prompt'));
  const latest = prompt.length - 1;
  if (latest < 1) throw Error();
  const assistant = shape(field(prompt, String(latest - 1)), 'role', 'content', 'providerOptions');
  const tool = shape(field(prompt, String(latest)), 'role', 'content', 'providerOptions');
  if (field(assistant, 'role') !== 'assistant' || field(tool, 'role') !== 'tool') throw Error();
  let remaining = INLINE_BYTES;
  const scalar = (value: unknown) => {
    if (typeof value !== 'string' || value.length === 0 || (remaining -= value.length) < 0 || !value.isWellFormed()) {
      throw Error();
    }
    return value;
  };
  const calls = new Map<string, string>();
  const parts = rows(field(assistant, 'content'));
  const toolCalls = [];
  for (let i = 0; i < parts.length; i++) {
    const part = field(parts, String(i));
    if (!plain(part)) throw Error();
    if (field(part, 'type') === 'text') {
      shape(part, 'type', 'text', 'providerOptions');
      if (typeof field(part, 'text') !== 'string') throw Error();
      continue;
    }
    shape(part, 'type', 'toolCallId', 'toolName', 'input', 'providerExecuted', 'providerOptions');
    const hosted = field(part, 'providerExecuted');
    if (field(part, 'type') !== 'tool-call' || (hosted !== undefined && hosted !== false)) throw Error();
    const id = scalar(field(part, 'toolCallId'));
    const name = scalar(field(part, 'toolName'));
    const short = name.startsWith('mcp__') ? name.slice(5).split('__').at(-1) ?? name : name;
    // Do not expose tool input to native or weaken protection for an ambiguous file read.
    if (calls.has(id) || /^(?:read_multiple_files|read|read_file|read_text_file|readFile|ReadFile)$/.test(short)) {
      throw Error();
    }
    calls.set(id, name);
    toolCalls.push({ type: 'tool_use', id, name });
  }

  // Reused IDs in earlier tool messages make the latest exchange ambiguous.
  for (let i = 0; i < latest - 1; i++) {
    const message = field(prompt, String(i));
    if (!plain(message)) throw Error();
    const role = field(message, 'role');
    if (role !== 'assistant' && role !== 'tool') continue;
    const earlier = rows(field(message, 'content'));
    if ((remaining -= earlier.length) < 0) throw Error();
    for (let j = 0; j < earlier.length; j++) {
      const part = field(earlier, String(j));
      if (!plain(part)) throw Error();
      const type = field(part, 'type');
      if ((type === 'tool-call' || type === 'tool-result') && calls.has(field(part, 'toolCallId') as string)) throw Error();
    }
  }

  const results = rows(field(tool, 'content'));
  if (!calls.size || calls.size !== results.length) throw Error();
  const paths = new Map<string, string>();
  const text = new Map<string, string>();
  const response = Array.from({ length: results.length }, (_, i) => {
    const part = shape(field(results, String(i)), 'type', 'toolCallId', 'toolName', 'output', 'providerOptions');
    const output = shape(field(part, 'output'), 'type', 'value', 'providerOptions');
    const id = scalar(field(part, 'toolCallId'));
    if (field(part, 'type') !== 'tool-result' || field(output, 'type') !== 'text' || !calls.has(id) ||
        calls.get(id) !== scalar(field(part, 'toolName'))) throw Error();
    calls.delete(id);
    const content = scalar(field(output, 'value'));
    const path = `/prompt/${latest}/content/${i}/output/value`;
    paths.set(`/messages/${latest}/content/${i}/content`, path);
    text.set(path, content);
    return { type: 'tool_result', tool_use_id: id, content };
  });
  // Preserve the full prefix length without projecting older content.
  const request = JSON.stringify({ messages: [
    ...Array.from({ length: latest - 1 }, () => ({ role: 'system' })),
    { role: 'assistant', content: toolCalls }, { role: 'user', content: response },
  ] });
  if (Buffer.byteLength(request) > INLINE_BYTES) throw Error();
  return { request, paths, text };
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

function gatewayWrapper<T extends object>(model: T, plan: Plan): T | undefined {
  if (methodSlot(model, 'specificationVersion') !== 'v4' || Reflect.get(model, 'provider', model) !== 'gateway') return;
  const entries: Record<string, unknown> = {};
  for (const name of ['doGenerate', 'doStream']) {
    const method = methodSlot(model, name);
    if (typeof method !== 'function') return;
    entries[name] = function (...args: unknown[]) {
      if (process.env.TOKENFOLD_SDK_OFF !== '1' && args.length === 1 && plain(args[0]) &&
          !Object.hasOwn(Object.prototype, 'toJSON') && !Object.hasOwn(Array.prototype, 'toJSON')) {
        try {
          const signal = field(args[0], 'abortSignal');
          if (signal === undefined || !signalAborted.call(signal)) {
            const { request, paths, text } = gatewayProjection(args[0]);
            checkCopyWidths(args[0], text.keys());
            const patches = plan('anthropic_messages', request).map(({ path, text }) => {
              const target = paths.get(path);
              if (!target) throw Error();
              return { path: target, text };
            });
            args[0] = apply(args[0], patches, text);
          }
        } catch { /* An unproven projection never replaces the caller's argument. */ }
      }
      return Reflect.apply(method, model, args);
    };
  }
  return overlay(model, entries);
}

/** Returns undefined for unsupported client shapes; does not patch the caller's client. */
export function providerWrapper<T extends object>(client: T, plan: Plan, only?: WrapperProtocol): T | undefined {
  if (!object(client)) return;
  if (only === 'ai_sdk') return gatewayWrapper(client, plan);
  function intercept(resource: unknown, protocol: NativeWrapperProtocol, methods: readonly string[] = ['create']) {
    if (!object(resource)) return;
    const entries: Record<string, unknown> = {};
    for (const name of methods) {
      const method = methodSlot(resource, name);
      if (typeof method !== 'function') {
        if (name === 'create') return;
        continue;
      }
      entries[name] = function (...args: unknown[]) {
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
      };
    }
    return overlay(resource, entries);
  }
  if (only === 'anthropic_messages') {
    const messages = intercept(methodSlot(client, 'messages'), only, ['create', 'stream']);
    return messages && overlay(client, { messages });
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
  if (Object.keys(entries).length) return overlay(client, entries);
  return only === undefined ? providerWrapper(client, plan, 'anthropic_messages') : undefined;
}
