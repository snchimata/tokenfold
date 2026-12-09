"""The 0.7 host facade. The Rust client owns policy, receipts, and accounting."""

from __future__ import annotations

from dataclasses import dataclass
import json
from threading import Lock
from typing import Generic, Literal, TypedDict, TypeVar, Unpack, cast

from . import _native
from .errors import InvalidInputError
from .types import JsonValue, _json

Mode = Literal["optimize", "observe", "passthrough"]
Fidelity = Literal["lossless", "reversible"]
Protocol = Literal["openai_chat", "openai_responses", "anthropic_messages"]
RETRIEVE_TOOL_NAME = "tokenfold_retrieve"
T = TypeVar("T")


class Policy(TypedDict, total=False):
    deadline_ms: int
    keep_ratio: float
    frozen_prefix_messages: int


class RequestOptions(TypedDict, total=False):
    mode: Mode
    fidelity: Fidelity
    representation: Literal["json", "folded"]
    target_tokens: int
    require_target: bool
    compressors: list[str]
    disable: list[str]
    policy: Policy


class PrepareOptions(RequestOptions, total=False):
    format: Literal["auto", "json", "text"]


class WrapOptions(TypedDict, total=False):
    mode: Mode
    fidelity: Fidelity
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


def _wire(value: object, code: str = "not_json", *, path_errors: bool = False) -> str:
    try:
        return _json(value, path_errors=path_errors)
    except InvalidInputError as error:
        raise InputError(code, str(error)) from None


def _reply(wire: str):
    result = json.loads(wire)
    if "error" in result:
        error = result["error"]
        cls = _ERRORS.get(error["class"], TokenfoldError)
        raise cls(error["code"], error["message"], error["retryable"], error.get("receipt"))
    return result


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
    def __init__(self, *, store: bool = False, namespace: str | None = None,
                 data_dir: str | None = None, **defaults: Unpack[PrepareOptions]) -> None:
        config = _wire({"store": store, "namespace": namespace, "data_dir": data_dir,
                        "defaults": defaults}, "bad_option")
        try:
            self._client = _native._SdkClient(config)
        except InvalidInputError as error:
            if str(error) == "needs_store":  # The native constructor returns a code, not prose.
                raise UnavailableError("needs_store", "this operation needs a store") from None
            raise InputError("bad_option", "invalid SDK client options") from None
        self._wrap_skips: dict[str, int] = {}
        self._wrap_lock = Lock()

    def prepare(self, value: JsonValue, **options: Unpack[PrepareOptions]) -> Decision[str]:
        kind, field = ("text", "text") if isinstance(value, str) else ("json", "value")
        source = _wire(value, path_errors=True)
        opts = _wire(options, "bad_option")
        wire = f'{{"input":{{"kind":"{kind}","{field}":{source}}},"options":{opts}}}'
        return Decision(**_reply(self._client.prepare_json(wire)))

    def prepare_request(self, body: T, *, protocol: Protocol,
                        **options: Unpack[RequestOptions]) -> Decision[T]:
        source = _wire(body)
        wire = _wire({"request": source, "protocol": protocol, "options": options}, "bad_option")
        result = _reply(self._client.prepare_request_json(wire))
        result["output"] = _reuse(body, json.loads(result["output"])) if result["changed"] else body
        return cast(Decision[T], Decision(**result))

    def restore(self, text_or_ref: str, *, query: str | None = None) -> str:
        wire = _wire({"text": text_or_ref, "query": query})
        return cast(str, _reply(self._client.restore_json(wire))["output"])

    @staticmethod
    def retrieve_tool(protocol: Protocol) -> dict[str, JsonValue]:
        return retrieve_tool(protocol)

    def wrap(self, client: T, *, protocol: Protocol | None = None, **options: Unpack[WrapOptions]) -> T:
        from ._provider_wrap import wrap_client

        wire = _wire(options, "bad_option")
        _reply(self._client.validate_wrapper_options_json(f'{{"options":{wire}}}'))
        return cast(T, wrap_client(client, protocol, wire, self._client, self._count_wrap_skip))

    def _count_wrap_skip(self, reason: str) -> None:
        with self._wrap_lock:
            self._wrap_skips[reason] = self._wrap_skips.get(reason, 0) + 1

    def stats(self) -> Stats:
        stats = _reply(self._client.stats_json())
        with self._wrap_lock:
            stats["calls"] += sum(self._wrap_skips.values())
            for reason, count in self._wrap_skips.items():
                stats["skips"][reason] = stats["skips"].get(reason, 0) + count
        return Stats(**stats)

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


def restore(text_or_ref: str, *, query: str | None = None) -> str:
    return _default_client().restore(text_or_ref, query=query)


def retrieve_tool(protocol: Protocol) -> dict[str, JsonValue]:
    tool = _native._sdk_retrieve_tool_json(protocol) if isinstance(protocol, str) else None
    if tool is None:
        raise InputError("bad_option", "unsupported retrieval tool protocol")
    return cast(dict[str, JsonValue], json.loads(tool))


def stats() -> Stats:
    return _default_client().stats()


def wrap(client: T, *, protocol: Protocol | None = None, **options: Unpack[WrapOptions]) -> T:
    return _default_client().wrap(client, protocol=protocol, **options)
