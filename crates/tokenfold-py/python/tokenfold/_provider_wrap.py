"""Provider-native copy and path edits; neither the SDK transport nor policy lives here."""

from asyncio import to_thread
from functools import wraps
from inspect import getattr_static, iscoroutinefunction, unwrap
import json
from os import getenv

from ._sdk import InputError, _log_preparation_skips, _opaque_tool_atom, _protected_wire, _reply, _wire, retrieve_tool


_INLINE_BYTES = 32 * 1024
_ROUTES = {
    "openai_chat": (("chat", "completions"), ("create",)),
    "openai_responses": (("responses",), ("create",)),
    "anthropic_messages": (("messages",), ("create", "stream")),
}
_UNWRAPPED = {
    "openai": (
        (("chat", "completions"), ("parse",)),
        (("responses",), ("parse",)),
        (("embeddings",), ("create",)),
    ),
    "anthropic": (
        (("messages",), ("parse", "count_tokens")),
        (("beta", "messages"), ("parse", "count_tokens", "tool_runner")),
    ),
}
_COPY = "_tokenfold_original_copy"


class _InlineCap(Exception):
    pass


def _same_schema(value, expected, checked_dict):
    # Follow only the bounded public schema, without invoking equality on custom objects.
    if type(value) is not type(expected):
        return False
    if type(expected) is dict:
        return (len(value) == len(expected) and checked_dict(value)
                and all(key in value and _same_schema(value[key], item, checked_dict)
                        for key, item in expected.items()))
    if type(expected) is list:
        return (len(value) == len(expected)
                and all(_same_schema(a, b, checked_dict) for a, b in zip(value, expected)))
    return value == expected


class _Projection:
    """Only keep Rust selector fields. Keep positional placeholders for opaque values."""

    def __init__(self, cap, retrieve_schema=None):
        self.remaining = cap
        self.retrieve_schema = retrieve_schema
        self.omitted_non_json = False

    def spend(self, size):
        if self.remaining is not None:
            self.remaining -= size
            if self.remaining < 0:
                raise _InlineCap

    def scalar(self, value):
        kind = type(value)
        if kind is str:
            self.spend(len(value))
            return value
        return value if kind is bool or kind is int else None

    def checked_dict(self, obj):
        if type(obj) is not dict:
            return False
        # Iteration can scan deleted slots too; charge allocated storage, not live keys.
        self.spend(dict.__sizeof__(obj) // 8)
        if any(type(key) is not str for key in obj):
            raise ValueError("wrapper dictionary keys must be strings")
        return True

    def fields(self, obj, *keys):
        self.spend(len(keys) + 2)
        return {key: self.scalar(obj[key]) for key in keys if key in obj} if self.checked_dict(obj) else {}

    def sequence(self, obj, project):
        kind = type(obj)
        if kind is not list and kind is not tuple:
            return None
        self.spend(len(obj) + 2)
        return [project(item) if type(item) is dict else None for item in obj]

    def text_parts(self, value, kind, user=False, *, chat_tool=False):
        def text(value):
            # Keep the slot for selection, but never serialize non-text values.
            if type(value) is not str:
                if not user and not self.omitted_non_json:
                    self.omitted_non_json = _opaque_tool_atom(value)
                return None
            return self.scalar(value[:4096] if user else value)

        if type(value) is not list and type(value) is not tuple:
            return text(value)

        def project(part):
            out = self.fields(part, "type")
            if out.get("type") == kind and "text" in part:
                out["text"] = text(part["text"])
            if chat_tool and "prompt_cache_breakpoint" in part:
                # Native selection protects any breakpoint, regardless of its private value.
                out["prompt_cache_breakpoint"] = None
            return out

        return self.sequence(value, project)

    def chat(self, message):
        out = self.fields(message, "role", "tool_call_id")
        if out.get("role") == "tool":
            out["content"] = self.text_parts(message.get("content"), "text", chat_tool=True)
        if out.get("role") == "user":
            out["content"] = self.text_parts(message.get("content"), "text", user=True)
        if out.get("role") == "assistant" and type(message.get("audio")) is dict:
            out["audio"] = {}
        if out.get("role") == "assistant" and "tool_calls" in message:
            out["tool_calls"] = self.sequence(message["tool_calls"], lambda call: {
                **self.fields(call, "id"), "function": self.fields(call.get("function"), "name"),
            })
        return out

    def anthropic(self, message):
        out = self.fields(message, "role")

        def block(item):
            fields = self.fields(item, "type", "id", "name", "tool_use_id", "is_error")
            if out.get("role") == "user" and fields.get("type") == "tool_result":
                fields["content"] = self.text_parts(item.get("content"), "text")
            if out.get("role") == "user" and fields.get("type") == "text" and type(item.get("text")) is str:
                fields["text"] = self.scalar(item["text"][:4096])
            if "cache_control" in item:
                fields["cache_control"] = self.fields(item["cache_control"], "type")
            return fields

        if "content" in message:
            content = message["content"]
            out["content"] = (self.scalar(content[:4096]) if out.get("role") == "user" and type(content) is str
                              else self.sequence(content, block))
        return out

    def response(self, item):
        out = self.fields(item, "type", "role", "call_id", "name", "namespace", "status")
        kind = out.get("type")
        if kind in ("function_call_output", "custom_tool_call_output"):
            out["output"] = self.text_parts(item.get("output"), "input_text")
        elif kind == "computer_call_output" and type(item.get("output")) is dict:
            out["output"] = self.fields(item["output"], "type")
        elif kind == "custom_tool_call" and type(item.get("input")) is str:
            # Prove the input shape without passing private grammar or file paths to native.
            out["input"] = ""
        if out.get("role") == "user":
            out["content"] = self.text_parts(item.get("content"), "input_text", user=True)
        return out

    def tool(self, tool, nested=False):
        out = self.fields(tool, "type", "name", "namespace")
        if "function" in tool:
            value = tool["function"]
            out["function"] = self.fields(value, "name")
            if type(value) is dict and "parameters" in value:
                out["function"]["parameters"] = self.schema(out["function"].get("name"), value["parameters"])
        for key in ("parameters", "input_schema"):
            if key in tool:
                out[key] = self.schema(out.get("name"), tool[key])
        if not nested and out.get("type") == "namespace" and "tools" in tool:
            out["tools"] = self.sequence(tool["tools"], lambda item: self.tool(item, True))
        return out

    def schema(self, name, value):
        if name == "tokenfold_retrieve" and self.retrieve_schema is not None:
            schema, schema_bytes = self.retrieve_schema
            if _same_schema(value, schema, self.checked_dict):
                self.spend(schema_bytes)
                return schema
        out = self.fields(value, "type")
        props = value.get("properties") if type(value) is dict else None
        if self.checked_dict(props) and "ref" in props:
            out["properties"] = {"ref": self.fields(props["ref"], "type")}
        return out

    def request(self, protocol, kwargs):
        out = self.fields(kwargs, "model", "previous_response_id")
        if "conversation" in kwargs:
            convo = kwargs["conversation"]
            out["conversation"] = self.fields(convo, "id") if type(convo) is dict else self.scalar(convo)
        if "tools" in kwargs:
            out["tools"] = self.sequence(kwargs["tools"], self.tool)
        if "tool_choice" in kwargs:
            choice = kwargs["tool_choice"]
            out["tool_choice"] = self.scalar(choice)
            if type(choice) is dict:
                out["tool_choice"] = self.fields(choice, "type", "name")
                if "function" in choice:
                    out["tool_choice"]["function"] = self.fields(choice["function"], "name")
        if protocol == "openai_responses":
            out["input"] = self.sequence(kwargs.get("input"), self.response)
        else:
            item = self.anthropic if protocol == "anthropic_messages" else self.chat
            out["messages"] = self.sequence(kwargs.get("messages"), item)
        return out


def _apply(original, baseline, patches, cap=None):
    if not patches:
        return original
    # Build the path tree once so every changed container is copied at most once.
    edits = {}
    for patch in patches:
        path = patch["path"]
        if not path.startswith("/"):
            raise ValueError("invalid wrapper patch path")
        node = edits
        for part in path[1:].split("/"):
            node = node.setdefault(part, {})
        node[None] = patch["text"]

    budget = _Projection(cap)

    def copy(value, source, tree):
        kind = type(value)
        if None in tree:
            if len(tree) != 1 or kind is not str or type(source) is not str or value != source:
                raise ValueError("wrapper request changed before patch")
            return tree[None]
        if kind is dict and type(source) is dict:
            budget.checked_dict(value)
            result = value.copy()
            for part, child in tree.items():
                result[part] = copy(value[part], source[part], child)
        elif (kind is list or kind is tuple) and type(source) is list:
            result = list(value)
            for part, child in tree.items():
                index = int(part)
                if index < 0 or str(index) != part:
                    raise ValueError("invalid wrapper patch index")
                result[index] = copy(value[index], source[index], child)
            if kind is tuple:
                return tuple(result)
        else:
            raise ValueError("invalid wrapper patch path")
        return result

    return copy(original, baseline, edits)


def _method(method, protocol, options, native, skip, notify, template, protect):
    tool = retrieve_tool(protocol)
    spec = tool.get("function", tool)
    schema = spec["input_schema" if protocol == "anthropic_messages" else "parameters"]
    retrieve_schema = (schema, len(_wire(schema).encode("utf-8")))

    def bypass(kwargs, reason):
        skip(reason)
        return kwargs, reason, None, None

    def deliver(receipt, reason, extra):
        if type(receipt) is str:
            _log_preparation_skips(receipt)
        else:
            _log_preparation_skips(reason, receipt, extra)
        if notify is not None:
            if isinstance(receipt, str):
                reason = receipt
                receipt = {**template, "bypass": {"source": "sdk", "reason": reason}}
                if reason == "env_off":
                    receipt["mode"] = "passthrough"
            notify(receipt)

    def prepare(kwargs, cap):
        try:
            projection = _Projection(cap, retrieve_schema)
            baseline = projection.request(protocol, kwargs)
            source = _wire(baseline)
            if cap is not None and len(source.encode("utf-8")) > cap:
                raise _InlineCap
            wire = f'{{"protocol":"{protocol}","request":{json.dumps(source, ensure_ascii=False)},"options":{options}}}'
        except _InlineCap:
            raise
        except Exception:
            return bypass(kwargs, "unsupported_shape")
        try:
            wire = _protected_wire(native, wire, protect, wrapper=True)
            reply = _reply(native.prepare_wrapper_json(wire))
            patches = reply["patches"]
            # Native preparation can release the GIL; a sibling may no longer be eligible.
            if patches and _Projection(cap, retrieve_schema).request(protocol, kwargs) != baseline:
                return kwargs, "preparation_failed", None, None
            prepared = _apply(kwargs, baseline, patches, cap)
            receipt = reply["receipt"]
            if projection.omitted_non_json:
                receipt["warnings"].append({
                    "code": "safety_downgrade", "severity": "info", "transform": None,
                    "message": "Omitted non-JSON tool text from the wrapper projection (not_json).",
                })
                skip("not_json", bypass=False)
            return prepared, receipt, reply.get("reason"), "not_json" if projection.omitted_non_json else None
        except Exception:
            return kwargs, "preparation_failed", None, None

    def inline(args, kwargs):
        if getenv("TOKENFOLD_SDK_OFF") == "1":
            return bypass(kwargs, "env_off")
        return bypass(kwargs, "unsupported_shape") if args else prepare(kwargs, _INLINE_BYTES)

    if iscoroutinefunction(unwrap(method)):
        @wraps(method)
        async def call(*args, **kwargs):
            try:
                prepared, receipt, reason, extra = inline(args, kwargs)
            except _InlineCap:
                prepared, receipt, reason, extra = await to_thread(prepare, kwargs, None)
            deliver(receipt, reason, extra)
            return await method(*args, **prepared)
    else:
        @wraps(method)
        def call(*args, **kwargs):
            try:
                prepared, receipt, reason, extra = inline(args, kwargs)
            except _InlineCap:
                prepared, receipt, reason, extra = bypass(kwargs, "inline_cap")
            deliver(receipt, reason, extra)
            return method(*args, **prepared)
    return call


def _resource(client, path, get):
    for part in path:
        client = get(client, part, None)
    return client


def _unknown():
    return InputError(
        "unknown_client",
        "cannot safely copy this client; supported shapes are OpenAI chat.completions.create or "
        "responses.create and Anthropic messages.create; use prepare_request",
    )


def _unwrapped(method, count, name):
    if iscoroutinefunction(unwrap(method)):
        @wraps(method)
        async def call(*args, **kwargs):
            count(name)
            return await method(*args, **kwargs)
    else:
        @wraps(method)
        def call(*args, **kwargs):
            count(name)
            return method(*args, **kwargs)
    return call


def wrap_client(source, protocol, options, native, skip, notify, templates, count_unwrapped, protect):
    if protocol is not None and (type(protocol) is not str or protocol not in _ROUTES):
        raise InputError("bad_option", "unsupported wrapper protocol")
    known = next((cls.__module__.split(".")[0] for cls in type(source).__mro__
                  if cls.__module__.split(".")[0] in ("openai", "anthropic")), None)

    def install(client, origin):
        if type(client) is not type(origin) or client is origin:
            raise _unknown()
        edits = []
        families = set()
        for route, (path, methods) in _ROUTES.items():
            family = route.split("_")[0]
            if (known and family != known) or (protocol and route != protocol):
                continue
            item = _resource(client, path, getattr)
            if not callable(getattr(item, "create", None)):
                continue
            old = _resource(origin, path, getattr_static)
            if old is item or (not known and not callable(getattr_static(old, "create", None))):
                raise _unknown()
            families.add(family)
            template = templates[route] if templates is not None else None
            for attr in methods:
                method = getattr(item, attr, None)
                if callable(method):
                    edits.append((item, attr, _method(method, route, options, native, skip, notify, template, protect)))
        if len(families) != 1:
            raise _unknown()
        original_copy = getattr(client, "copy", None)
        if not callable(original_copy):
            raise _unknown()
        for target, attr, method in edits:
            setattr(target, attr, method)
        for path, methods in _UNWRAPPED[next(iter(families))]:
            try:
                item = _resource(client, path, getattr)
                if item is None or item is _resource(origin, path, getattr_static):
                    continue
                for attr in methods:
                    method = getattr(item, attr, None)
                    if callable(method):
                        name = ".".join((*path, attr))
                        setattr(item, attr, _unwrapped(method, count_unwrapped, name))
            except Exception:
                # Telemetry is optional when a helper cannot be isolated on the copy.
                continue
        setattr(client, _COPY, original_copy)

        def copying(method):
            @wraps(method)
            def copied(*args, **kwargs):
                return install(method(*args, **kwargs), client)
            return copied

        for name in ("copy", "with_options"):
            method = getattr(client, name, None)
            if callable(method):
                setattr(client, name, copying(method))
        return client

    try:
        copy = getattr(source, _COPY, None) or getattr(source, "copy", None)
        if not callable(copy):
            raise _unknown()
        return install(copy(), source)
    except Exception:
        raise _unknown() from None
