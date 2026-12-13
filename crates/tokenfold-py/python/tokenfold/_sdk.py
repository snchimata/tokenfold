"""The 0.7 host facade. The Rust client owns policy, receipts, and accounting."""

from __future__ import annotations

from asyncio import CancelledError
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from inspect import iscoroutine, iscoroutinefunction
import json
from logging import DEBUG, getLogger
from math import isfinite
from os import PathLike, fspath
from threading import Lock
from types import MappingProxyType
from typing import Generic, Literal, NotRequired, Self, TypedDict, TypeVar, Unpack, cast
from uuid import uuid4

from . import _native
from .accounting import TokenCount
from .errors import InvalidInputError
from .types import AccountingScope, CountBasis, JsonValue, _JsonBudgetExceeded, _json

Mode = Literal["optimize", "observe", "passthrough"]
Fidelity = Literal["lossless", "reversible", "lossy"]
_FrameProtocol = Literal["openai_chat", "openai_responses", "anthropic_messages"]
Protocol = _FrameProtocol | Literal["gemini_generate"]
RETRIEVE_TOOL_NAME = "tokenfold_retrieve"
_RAW_REQUEST_BYTES = 8 * 1024 * 1024
T = TypeVar("T")
ReceiptHook = Callable[[Mapping[str, object]], None]
_logger = getLogger("tokenfold")
_helper_logger = getLogger(__name__)

# Only terminal SDK reason codes are safe to publish, never receipt messages or paths.
_DIAGNOSTIC_SKIPS = frozenset({
    "already_compact", "analysis_intent", "candidate_reverted", "count_unavailable",
    "counter_growth", "counter_unverified", "deadline", "env_off", "invalid_json",
    "model_limits_unknown", "no_eligible_result", "no_retrieve_tool", "no_supported_units",
    "no_verified_savings", "not_json", "output_reserve_exhausted", "passthrough",
    "protected_rows", "recent_turn", "restore_limit", "retrieval_probe_unavailable",
    "retrieval_replay", "retrieve_loop_guard", "retrieve_tool_overhead", "secret_detected",
    "store_unavailable", "stored_original", "target_already_met", "unchanged", "unit_rejected",
    "unsafe_number", "unsupported_protocol", "workflow_tag",
    "inline_cap", "preparation_failed", "unsupported_shape",  # Python wrapper only.
})


def _log_preparation_skips(reason, receipt=None, extra=None):
    try:
        if not _logger.isEnabledFor(DEBUG):
            return
        reasons = [reason]
        if receipt is not None:
            reasons.append((receipt.get("bypass") or {}).get("reason"))
            reasons.extend(unit.get("skip_reason") for unit in receipt.get("units", ()))
        reasons.append(extra)
    except (Exception, CancelledError):
        return
    for code in dict.fromkeys(r for r in reasons if type(r) is str and r in _DIAGNOSTIC_SKIPS):
        try:
            _logger.debug("SDK preparation skipped: %s", code)
        except (Exception, CancelledError):
            pass  # Application logging handlers cannot interrupt SDK preparation or send.


@dataclass(frozen=True, slots=True, repr=False)
class CountInput:
    payload: str
    scope: AccountingScope
    purpose: Literal["original", "candidate"]


CounterHook = Callable[[CountInput], tuple[int | None, CountBasis]]


@dataclass(frozen=True, slots=True)
class ProtectUnit:
    """Provider unit metadata only. Size is in bytes."""
    role: str
    tool: str | None
    kind: str
    size: int


ProtectHook = Callable[[ProtectUnit], bool]


class DoctorCheck(TypedDict):
    status: Literal["ok", "failed", "warning", "not_run"]
    reason: NotRequired[str]


class DoctorReport(TypedDict):
    native_version: str
    platform: dict[str, str]
    runtime: dict[str, str]
    provider_sdks: dict[str, str]
    sdk_off: bool
    checks: dict[str, DoctorCheck]


def _doctor_facts() -> str:
    from importlib.metadata import version
    from platform import python_version

    providers = {}
    for name in ("openai", "anthropic"):
        try:
            installed = version(name)
        except Exception:
            continue  # Missing or unreadable optional package metadata.
        if type(installed) is str and len(installed) <= 64:
            providers[name] = installed
    return json.dumps({"runtime": {"name": "python", "version": python_version()},
                       "provider_sdks": providers})


class Policy(TypedDict, total=False):
    deadline_ms: int
    reserve_output_tokens: int
    keep_ratio: float
    frozen_prefix_messages: int
    protect_recent_turns: int
    exclude_tools: Sequence[str]
    protect_reads: bool
    read_lifecycle: bool
    compress_user_messages: bool
    compress_system: bool
    min_unit_tokens: int
    min_lossy_tokens: int
    min_items: int
    shell_lossy_min_chars: int


class _ReceiptOptions(TypedDict, total=False):
    on_receipt: ReceiptHook | None


class _CommonOptions(_ReceiptOptions, total=False):
    counter: CounterHook | None
    preserve_patterns: list[str]
    model: str | None
    mode: Mode
    fidelity: Fidelity
    allow_unrecoverable: bool
    representation: Literal["json", "folded"]
    target_tokens: int
    require_target: bool
    compressors: list[str]
    disable: list[str]
    policy: Policy


class RequestOptions(_CommonOptions, total=False):
    protect: ProtectHook | None


class _RawRequestPolicy(TypedDict, total=False):
    deadline_ms: int
    frozen_prefix_messages: int
    min_unit_tokens: int


class RawRequestOptions(_ReceiptOptions, total=False):
    protect: ProtectHook | None
    counter: CounterHook | None
    model: str | None
    mode: Mode
    target_tokens: int
    require_target: bool
    policy: _RawRequestPolicy


FormatHint = Literal[
    "auto", "text", "json", "json_messages", "search", "build_log", "diff", "html",
    "table", "config", "prose", "git_status", "binary", "code:rust", "code:python",
    "code:javascript", "code:typescript", "code:shell", "code:go", "code:c", "code:cpp",
    "code:java", "code:csharp", "code:unknown",
]


class PrepareOptions(_CommonOptions, total=False):
    format: FormatHint
    query: str | None


class _ClientOptions(PrepareOptions, total=False):
    protect: ProtectHook | None


class SavedContext(TypedDict):
    key: str
    output: str


class RestoreOptions(TypedDict, total=False):
    query: str | None
    protocol: _FrameProtocol


class WrapOptions(_ReceiptOptions, total=False):
    protect: ProtectHook | None
    preserve_patterns: list[str]
    model: str | None
    mode: Mode
    fidelity: Fidelity
    allow_unrecoverable: bool
    representation: Literal["json", "folded"]
    compressors: list[str]
    disable: list[str]
    policy: Policy


class TokenfoldError(Exception):
    def __init__(self, code: str, message: str, retryable: bool = False,
                 receipt: dict[str, JsonValue] | None = None) -> None:
        super().__init__(message)
        self.code = code
        self.retryable = retryable
        self.receipt = receipt


class InputError(TokenfoldError): ...
class RefusedError(TokenfoldError): ...
class BudgetError(TokenfoldError): ...
class UnavailableError(TokenfoldError): ...
class MissingError(TokenfoldError): ...


_ERRORS = {
    "input_error": InputError, "refused_error": RefusedError, "budget_error": BudgetError,
    "unavailable_error": UnavailableError, "missing_error": MissingError,
}


@dataclass(frozen=True, slots=True, repr=False)
class Decision(Generic[T]):
    output: T
    kind: str
    mode: Mode
    fidelity: Fidelity
    changed: bool
    reason: str | None
    tokens_before: int | None
    tokens_after: int | None
    saved: int | None
    would_save: int | None
    exact: bool
    budget_status: Literal["met", "unmet", "unknown"] | None
    receipt: dict[str, JsonValue]

    def __str__(self) -> str:
        if self.tokens_after is None or self.tokens_before is None:
            count = "unknown local token count"
        else:
            tokens = f"{self.tokens_before:,} -> {self.tokens_after:,}" if self.changed else f"{self.tokens_after:,}"
            basis = "exact" if self.exact else "estimated"
            count = f"{tokens} local tokens ({basis})"
        outcome = self.fidelity if self.changed else f"unchanged ({self.reason or 'kept'})"
        return f"{self.kind}: {count}, {outcome}"

    __repr__ = __str__


@dataclass(frozen=True, slots=True)
class LedgerStats:
    window: str | None
    recorded_calls: int
    changed: int
    observed_calls: int
    tokens_before: int
    tokens_after: int
    saved: int
    would_save: int
    exact_calls: int
    saved_cost: float | None = field(default=None, kw_only=True)
    saved_cost_basis: Literal["estimated"] | None = field(default=None, kw_only=True)


@dataclass(frozen=True, slots=True)
class Stats:
    calls: int
    changed: int
    tokens_before: int
    tokens_after: int
    saved: int
    would_save: int
    exact_calls: int
    by_kind: dict[str, int]
    by_tool: dict[str, int]
    skips: dict[str, int]
    retrieval: dict[str, int]
    hook_errors: int
    unwrapped_calls: int
    saved_cost: float | None = field(default=None, kw_only=True)
    saved_cost_basis: Literal["estimated"] | None = field(default=None, kw_only=True)

    @property
    def ledger(self) -> LedgerStats | None:
        return None


@dataclass(frozen=True, slots=True)
class _StatsWithLedger(Stats):
    ledger: LedgerStats


def _wire(value: object, code: str = "not_json", *, path_errors: bool = False,
          max_units: int | None = None) -> str:
    try:
        return _json(value, path_errors=path_errors, max_units=max_units)
    except _JsonBudgetExceeded:
        raise RefusedError("too_large", "handoff input exceeds the byte limit") from None
    except InvalidInputError as error:
        raise InputError(code, str(error)) from None


_OPAQUE_PART_FIELDS = {
    "openai_chat": "opaque_chat_part",
    "anthropic_messages": "opaque_anthropic_part",
    "openai_responses": "opaque_responses_part",
}
_MAX_OPAQUE_SLOTS = 16
_MAX_HANDOFF_JSON_UNITS = 1024 * 1024
_MAX_HANDOFF_OPTION_UNITS = 1024


def _opaque_tool_atom(value):
    kind = type(value)
    if kind is int:
        return not -(2**53 - 1) <= value <= 2**53 - 1
    if kind is float:
        return not isfinite(value) or (value.is_integer() and abs(value) > 2**53 - 1)
    # Never inspect typed values or mask an invalid member of a JSON container.
    return value is not None and kind is not str and kind is not bool and kind is not list and kind is not dict


def _opaque_tool_shape(body, protocol):
    # Only project known tool text slots; native validates every affected exchange.
    paths = []

    def fields(value):
        return type(value) is dict and all(type(key) is str for key in value)

    def opaque_part(parts, expected_kind="text"):
        if type(parts) is not list:
            if not _opaque_tool_atom(parts):
                return None
            if len(paths) == _MAX_OPAQUE_SLOTS:
                raise InputError("not_json", "too many opaque tool text slots")
            return None, [None]
        edits = []
        for j, part in enumerate(parts):
            if not fields(part) or type(kind := part.get("type")) is not str or kind != expected_kind:
                continue
            if _opaque_tool_atom(part.get("text")):
                if len(paths) + len(edits) == _MAX_OPAQUE_SLOTS:
                    raise InputError("not_json", "too many opaque tool text slots")
                edits.append((j, {**part, "text": None}))
        if not edits:
            return None
        copy = parts.copy()
        for index, part in edits:
            copy[index] = part
        return copy, [index for index, _ in edits]

    responses = protocol == "openai_responses"
    item_key = "input" if responses else "messages"
    content_key = "output" if responses else "content"
    if not fields(body) or type(items := body.get(item_key)) is not list:
        return None

    item_edits = []
    if responses:
        for i, item in enumerate(items):
            if (not fields(item) or type(kind := item.get("type")) is not str
                    or kind not in ("function_call_output", "custom_tool_call_output")):
                continue
            if (projected := opaque_part(item.get("output"), "input_text")) is not None:
                parts, indices = projected
                paths.extend([i, part] for part in indices)
                item_edits.append((i, {**item, content_key: parts}))
    else:
        anthropic = protocol == "anthropic_messages"
        expected_role = "user" if anthropic else "tool"
        for i, message in enumerate(items):
            if not fields(message) or type(role := message.get("role")) is not str or role != expected_role:
                continue
            content = message.get("content")
            if not anthropic:
                if (projected := opaque_part(content)) is not None:
                    parts, indices = projected
                    paths.extend([i, part] for part in indices)
                    item_edits.append((i, {**message, content_key: parts}))
                continue
            if type(content) is not list:
                continue
            results = None
            for j, result in enumerate(content):
                if not fields(result) or type(kind := result.get("type")) is not str or kind != "tool_result":
                    continue
                if (projected := opaque_part(result.get("content"))) is not None:
                    parts, indices = projected
                    paths.extend([i, j, part] for part in indices)
                    if results is None:
                        results = content.copy()
                    results[j] = {**result, "content": parts}
            if results is not None:
                item_edits.append((i, {**message, content_key: results}))

    if not paths:
        return None
    copy = items.copy()
    for index, item in item_edits:
        copy[index] = item
    return {**body, item_key: copy}, paths


def _reply(wire: str):
    result = json.loads(wire)
    if "error" in result:
        error = result["error"]
        cls = _ERRORS.get(error["class"], TokenfoldError)
        raise cls(error["code"], error["message"], error["retryable"], error.get("receipt"))
    return result


def _receipt_hook(hook: ReceiptHook | None) -> ReceiptHook | None:
    if hook is not None and (not callable(hook) or iscoroutinefunction(hook)):
        raise InputError("bad_option", "on_receipt must be a synchronous callable or None")
    return hook


def _counter_hook(counter: CounterHook | None) -> CounterHook | None:
    if counter is not None and (not callable(counter) or iscoroutinefunction(counter)):
        raise InputError("bad_option", "counter must be a synchronous callable or None")
    return counter


def _protect_hooks(hook: ProtectHook | None, defaults: tuple[ProtectHook, ...] = ()) -> tuple[ProtectHook, ...]:
    if hook is None:
        return defaults
    if not callable(hook) or iscoroutinefunction(hook):
        raise InputError("bad_option", "protect must be a synchronous callable or None")
    return (*defaults, hook)


def _protected_wire(native: _native._SdkClient, wire: str, hooks: tuple[ProtectHook, ...],
                    *, wrapper: bool = False, stepped: bool = False) -> str:
    if not hooks:
        return wire
    units = _reply(native.protection_units_json(wire, wrapper, stepped))["units"]
    allowed = []
    for item in units:
        unit = ProtectUnit(item["role"], item["tool"], item["kind"], item["size"])
        for hook in hooks:
            try:
                result = cast(Callable[[ProtectUnit], object], hook)(unit)
                if iscoroutine(result):
                    result.close()
                if type(result) is not bool:
                    raise ValueError()
            except Exception:
                raise InputError("bad_option", "protect must return a boolean") from None
            if result:
                break
        else:
            allowed.append(item["path"])
    # Snapshot before callbacks: never rebuild the native request from mutable host objects.
    call = json.loads(wire)
    call["options"].setdefault("policy", {})["allowed_unit_paths"] = allowed
    return _wire(call, "bad_option")


def _counter_id(counter: CounterHook) -> str:
    try:
        value = getattr(counter, "id", None)
        if value is None:
            value = getattr(counter, "__qualname__", type(counter).__qualname__)
        if type(value) is str:
            value.encode("utf-8")
            return value
    except Exception:
        pass
    raise InputError("bad_option", "invalid counter id")


def _freeze_receipt(value):
    if isinstance(value, dict):
        return MappingProxyType({key: _freeze_receipt(item) for key, item in value.items()})
    if isinstance(value, list):
        return tuple(map(_freeze_receipt, value))
    return value


def _reuse(original, output):
    """Rebuild changed paths only; the provider adapter chose what was rewritten."""
    if type(original) is not type(output):
        return output
    if isinstance(output, dict):
        for key, item in output.items():
            if key in original:
                output[key] = _reuse(original[key], item)
        if original.keys() == output.keys() and all(output[k] is original[k] for k in output):
            return original
    elif isinstance(output, list):
        for i in range(min(len(original), len(output))):
            output[i] = _reuse(original[i], output[i])
        if len(original) == len(output) and all(a is b for a, b in zip(original, output)):
            return original
    elif original == output:
        return original
    return output


class Tokenfold:
    def __init__(self, *, store: bool = False, ledger: bool = False, namespace: str | None = None,
                 data_dir: str | None = None, **defaults: Unpack[_ClientOptions]) -> None:
        self._open({"store": store, "ledger": ledger, "namespace": namespace, "data_dir": data_dir}, defaults)

    @classmethod
    def from_config(cls, path: str | PathLike[str] | None = None, *, store: bool = False, ledger: bool = False,
                    namespace: str | None = None, data_dir: str | None = None,
                    **defaults: Unpack[_ClientOptions]) -> Self:
        """Opt in to CLI config discovery or load an explicitly named TOML file."""
        try:
            config_path = None if path is None else fspath(path)
        except (TypeError, ValueError):
            raise InputError("bad_option", "invalid SDK config path") from None
        if config_path is not None and (not isinstance(config_path, str) or not config_path):
            raise InputError("bad_option", "invalid SDK config path")
        client = cls.__new__(cls)
        client._open({"store": store, "ledger": ledger, "namespace": namespace, "data_dir": data_dir,
                      "config_path": config_path}, defaults)
        return client

    def _open(self, config_options: dict[str, object], defaults: _ClientOptions) -> None:
        self._protect = _protect_hooks(defaults.pop("protect", None))
        self._on_receipt = _receipt_hook(defaults.pop("on_receipt", None))
        self._counter = _counter_hook(defaults.pop("counter", None))
        config = _wire({**config_options, "defaults": defaults}, "bad_option")
        try:
            self._client = _native._SdkClient(config)
        except InvalidInputError as error:
            if str(error) == "needs_store":  # The native constructor returns a code, not prose.
                raise UnavailableError("needs_store", "this operation needs a store") from None
            raise InputError("bad_option", "invalid SDK client options") from None
        self._wrap_skips: dict[str, int] = {}
        self._wrap_bypass_calls = 0
        self._hook_errors = 0
        self._unwrapped_calls = 0
        self._unwrapped_entries: set[str] = set()
        self._wrap_lock = Lock()

    def prepare(self, value: JsonValue, **options: Unpack[PrepareOptions]) -> Decision[str]:
        hook = _receipt_hook(options.pop("on_receipt", self._on_receipt))
        counter = _counter_hook(options.pop("counter", self._counter))
        source = _wire(value, path_errors=True)
        kind, field = ("text", "text") if type(value) is str else ("json", "value")
        opts = _wire(options, "bad_option")
        wire = f'{{"input":{{"kind":"{kind}","{field}":{source}}},"options":{opts}}}'
        result = self._prepare(wire, False, counter)
        return Decision(**self._completed_reply(result, hook))

    def prepare_request(self, body: T, *, protocol: Protocol,
                        **options: Unpack[RequestOptions]) -> Decision[T]:
        protect = _protect_hooks(options.pop("protect", None), self._protect)
        hook = _receipt_hook(options.pop("on_receipt", self._on_receipt))
        counter = _counter_hook(options.pop("counter", self._counter))
        opaque = None
        try:
            source = _wire(body)
        except InputError as error:
            if type(protocol) is not str or protocol not in _OPAQUE_PART_FIELDS:
                raise
            if (shape := _opaque_tool_shape(body, protocol)) is None:
                raise
            try:
                source = _wire(shape[0], path_errors=True)
            except InputError:
                raise error from None
            opaque = shape[1]
            counter = None  # A structural projection is never a countable request.
        call: dict[str, object] = {"request": source, "protocol": protocol, "options": options}
        if opaque is not None:
            if len(opaque) == 1:
                call[_OPAQUE_PART_FIELDS[protocol]] = opaque[0]
            else:
                call["opaque_tool_slots"] = opaque
        wire = _wire(call, "bad_option")
        if opaque is None:
            wire = _protected_wire(self._client, wire, protect, stepped=counter is not None)
        result = self._completed_reply(self._prepare(wire, True, counter), hook)
        if protect and opaque is None:
            # Reuse host references only if the hook left the input alone.
            try:
                unchanged = _wire(body) == source
            except InputError:
                unchanged = False
            if not unchanged:
                body = json.loads(source)
        result["output"] = _reuse(body, json.loads(result["output"])) if opaque is None and result["changed"] else body
        return cast(Decision[T], Decision(**result))

    def prepare_request_json(self, request: str, *, protocol: Literal["gemini_generate"],
                             **options: Unpack[RawRequestOptions]) -> Decision[str]:
        """Prepare already serialized Gemini JSON without reserializing its contents."""
        protect = _protect_hooks(options.pop("protect", None), self._protect)
        hook = _receipt_hook(options.pop("on_receipt", self._on_receipt))
        counter = _counter_hook(options.pop("counter", self._counter))
        policy = options.get("policy", {})
        if (type(protocol) is not str or protocol != "gemini_generate"
                or options.keys() - {"mode", "model", "target_tokens", "require_target", "policy"}
                or type(policy) is not dict
                or policy.keys() - {"deadline_ms", "frozen_prefix_messages", "min_unit_tokens"}):
            raise InputError("bad_option", "unsupported raw request option")
        if type(request) is not str:
            raise InputError("not_json", "expected raw JSON text")
        try:
            if len(request) > _RAW_REQUEST_BYTES or len(request.encode("utf-8")) > _RAW_REQUEST_BYTES:
                raise RefusedError("too_large", "raw request exceeds the UTF-8 byte limit")
        except UnicodeError:
            raise InputError("not_json", "invalid Unicode in raw JSON text") from None
        settings = {**options, "fidelity": "lossless", "representation": "json", "allow_unrecoverable": False}
        wire = _wire({"request": request, "protocol": protocol, "options": settings}, "bad_option")
        wire = _protected_wire(self._client, wire, protect, stepped=counter is not None)
        return cast(Decision[str], Decision(**self._completed_reply(self._prepare(wire, True, counter), hook)))

    def _prepare(self, wire: str, request: bool, counter: CounterHook | None) -> str:
        if counter is None:
            return (self._client.prepare_request_json if request else self._client.prepare_json)(wire)
        counter_id = _counter_id(counter)
        try:
            session = self._client.begin_prepare(wire, counter_id, request)
        except InvalidInputError:
            raise InputError("bad_option", "invalid counter id") from None
        action = json.loads(session.action())
        hook_errors = 0
        while action["action"] == "count":
            try:
                if _counter_id(counter) != counter_id:
                    raise ValueError()
                raw = cast(Callable[[CountInput], object], counter)(
                    CountInput(action["payload"], action["scope"], action["purpose"]))
                if iscoroutine(raw):
                    raw.close()
                if type(raw) is not tuple or len(raw) != 2 or type(raw[1]) is not str or _counter_id(counter) != counter_id:
                    raise ValueError()
                count = TokenCount(*raw)
            except Exception:
                hook_errors += 1
                count = TokenCount(None, "unavailable")
            action = json.loads(session.step(json.dumps({"candidate_id": action["candidate_id"],
                "counter_id": counter_id, "tokens": count.tokens, "basis": count.basis})))
        result = session.finish()
        if hook_errors:
            self._count_hook_error(hook_errors)
        return result

    def restore(self, text_or_ref: str, **options: Unpack[RestoreOptions]) -> str:
        if options.keys() - {"query", "protocol"}:
            raise InputError("bad_option", "invalid restore options")
        wire = _wire({"text": text_or_ref, **options})
        return cast(str, _reply(self._client.restore_json(wire))["output"])

    def save(self, value: JsonValue, *, key: str | None = None, ttl: int | None = None) -> SavedContext:
        """Save a local value and return its handoff key and compact text."""
        source = _wire(value, path_errors=True, max_units=_MAX_HANDOFF_JSON_UNITS)
        params = _wire({"key": key, "ttl": ttl}, "bad_option", max_units=_MAX_HANDOFF_OPTION_UNITS)
        call = f'{{"op":"save","value":{source},{params[1:]}'
        return cast(SavedContext, _reply(self._client.handoff_json(call)))

    def load(self, key: str) -> JsonValue:
        """Return the original value or raise MissingError for an absent or expired key."""
        call = _wire({"op": "load", "key": key}, "bad_option", max_units=_MAX_HANDOFF_OPTION_UNITS)
        return cast(JsonValue, _reply(self._client.handoff_json(call))["value"])

    def keys(self) -> list[str]:
        """List the live handoff keys in this client's namespace."""
        return cast(list[str], _reply(self._client.handoff_json('{"op":"keys"}'))["keys"])

    def delete(self, key: str) -> bool:
        """Remove the original; return False when its key is absent."""
        call = _wire({"op": "delete", "key": key}, "bad_option", max_units=_MAX_HANDOFF_OPTION_UNITS)
        return cast(bool, _reply(self._client.handoff_json(call))["deleted"])

    @staticmethod
    def retrieve_tool(protocol: _FrameProtocol) -> dict[str, JsonValue]:
        return retrieve_tool(protocol)

    def wrap(self, client: T, *, protocol: _FrameProtocol | None = None, **options: Unpack[WrapOptions]) -> T:
        from ._provider_wrap import wrap_client

        protect = _protect_hooks(options.pop("protect", None), self._protect)
        hook = _receipt_hook(options.pop("on_receipt", self._on_receipt))
        wire = _wire(options, "bad_option")
        templates = ',"receipt_templates":true' if hook is not None else ''
        checked = _reply(self._client.validate_wrapper_options_json(f'{{"options":{wire}{templates}}}'))
        notify = (lambda receipt: self._notify(hook, receipt)) if hook is not None else None
        return cast(T, wrap_client(client, protocol, wire, self._client, self._count_wrap_skip,
                                   notify, checked.get("receipts"), self._count_unwrapped, protect))

    def _notify(self, hook: ReceiptHook, receipt: dict[str, JsonValue]) -> None:
        try:
            if not receipt.get("request_id"):
                receipt["request_id"] = str(uuid4())
            result = cast(Callable[[Mapping[str, object]], object], hook)(_freeze_receipt(receipt))
            if not iscoroutine(result):
                return
            result.close()
        except (Exception, CancelledError):
            pass
        self._count_hook_error()

    def _count_hook_error(self, count: int = 1) -> None:
        with self._wrap_lock:
            self._hook_errors += count

    def _completed_reply(self, wire: str, hook: ReceiptHook | None):
        try:
            result = _reply(wire)
        except TokenfoldError as error:
            if hook is not None and error.receipt is not None:
                self._notify(hook, error.receipt)
            raise
        if hook is not None:
            self._notify(hook, result["receipt"])
        _log_preparation_skips(result.get("reason"), result["receipt"])
        return result

    def _count_wrap_skip(self, reason: str, *, bypass: bool = True) -> None:
        with self._wrap_lock:
            self._wrap_skips[reason] = self._wrap_skips.get(reason, 0) + 1
            self._wrap_bypass_calls += bypass

    def _count_unwrapped(self, name: str) -> None:
        with self._wrap_lock:
            self._unwrapped_calls += 1
            if name in self._unwrapped_entries:
                return
            self._unwrapped_entries.add(name)
        try:
            _helper_logger.debug("Passing through provider helper %s", name)
        except Exception:
            pass  # Diagnostics must not prevent the provider call.

    def stats(self, *, since: str | None = None) -> Stats:
        if since is not None and (type(since) is not str or len(since) > 256):
            raise InputError("bad_option", "invalid SDK ledger window")
        # A projection skip follows the native call it describes.
        with self._wrap_lock:
            hook_errors = self._hook_errors
            unwrapped_calls = self._unwrapped_calls
            bypass_calls = self._wrap_bypass_calls
            wrap_skips = self._wrap_skips.copy()
        stats = _reply(self._client.stats_json() if since is None else self._client.stats_json(since))
        ledger = stats.pop("ledger", None)
        stats.update(hook_errors=hook_errors, unwrapped_calls=unwrapped_calls)
        stats["calls"] += bypass_calls
        for reason, count in wrap_skips.items():
            stats["skips"][reason] = stats["skips"].get(reason, 0) + count
        return Stats(**stats) if ledger is None else _StatsWithLedger(**stats, ledger=LedgerStats(**ledger))

    def doctor(self) -> DoctorReport:
        """Report local setup without contacting providers or starting tools."""
        return cast(DoctorReport, _reply(self._client.doctor_json(_doctor_facts())))

    def close(self) -> None:
        self._client.close()

    def __enter__(self) -> Tokenfold:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


_default: Tokenfold | None = None
_default_lock = Lock()


def _default_client() -> Tokenfold:
    global _default
    with _default_lock:
        if _default is None:
            _default = Tokenfold()
        return _default


def prepare(value: JsonValue, **options: Unpack[PrepareOptions]) -> Decision[str]:
    return _default_client().prepare(value, **options)


def prepare_request(body: T, *, protocol: Protocol,
                    **options: Unpack[RequestOptions]) -> Decision[T]:
    return _default_client().prepare_request(body, protocol=protocol, **options)


def prepare_request_json(request: str, *, protocol: Literal["gemini_generate"],
                         **options: Unpack[RawRequestOptions]) -> Decision[str]:
    return _default_client().prepare_request_json(request, protocol=protocol, **options)


def restore(text_or_ref: str, **options: Unpack[RestoreOptions]) -> str:
    return _default_client().restore(text_or_ref, **options)


def doctor() -> DoctorReport:
    return _default_client().doctor()


def retrieve_tool(protocol: _FrameProtocol) -> dict[str, JsonValue]:
    tool = _native._sdk_retrieve_tool_json(protocol) if isinstance(protocol, str) else None
    if tool is None:
        raise InputError("bad_option", "unsupported retrieval tool protocol")
    return cast(dict[str, JsonValue], json.loads(tool))


def stats(*, since: str | None = None) -> Stats:
    return _default_client().stats(since=since)


def wrap(client: T, *, protocol: _FrameProtocol | None = None, **options: Unpack[WrapOptions]) -> T:
    return _default_client().wrap(client, protocol=protocol, **options)
