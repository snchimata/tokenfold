"""Read-only preparation of history and explicit, content-free receipt metrics."""

from __future__ import annotations

import asyncio
from collections.abc import Callable, Sequence
from threading import Lock

from langchain_core.callbacks import BaseCallbackHandler
from langchain_core.chat_history import BaseChatMessageHistory
from langchain_core.messages import BaseMessage, HumanMessage

from ... import Decision
from ...lowlevel import count
from ._messages import prepare_tool_messages


class TokenfoldChatMessageHistory(BaseChatMessageHistory):
    """Prepare older tools on read; writes go unchanged to the underlying store.

    The threshold sums local o200k_base counts of string message contents,
    including protected turns. Each human message starts a new turn.
    """

    def __init__(
        self,
        inner: BaseChatMessageHistory,
        threshold_tokens: int = 1024,
        keep_recent_turns: int = 1,
        *,
        on_receipt: Callable[[Decision[str]], None] | None = None,
    ) -> None:
        for name, value in (("threshold_tokens", threshold_tokens), ("keep_recent_turns", keep_recent_turns)):
            if type(value) is not int or value < 0:
                raise ValueError(f"{name} must be a nonnegative integer")
        self.inner = inner
        self.threshold_tokens = threshold_tokens
        self.keep_recent_turns = keep_recent_turns
        self.on_receipt = on_receipt

    def _view(self, messages: Sequence[BaseMessage]) -> list[BaseMessage]:
        items = list(messages)
        end = len(items)
        remaining = self.keep_recent_turns
        while remaining and end:
            end -= 1
            if isinstance(items[end], HumanMessage):
                remaining -= 1
        if not end:
            return items
        needed = self.threshold_tokens
        for message in items:
            if needed <= 0:
                break
            if isinstance(message.content, str):
                needed -= count(message.content).tokens or 0
        if needed > 0:
            return items
        return prepare_tool_messages(items[:end], on_receipt=self.on_receipt) + items[end:]

    @property
    def messages(self) -> list[BaseMessage]:
        return self._view(self.inner.messages)

    async def aget_messages(self) -> list[BaseMessage]:
        return await asyncio.to_thread(self._view, await self.inner.aget_messages())

    def add_messages(self, messages: Sequence[BaseMessage]) -> None:
        self.inner.add_messages(messages)

    async def aadd_messages(self, messages: Sequence[BaseMessage]) -> None:
        await self.inner.aadd_messages(messages)

    def clear(self) -> None:
        self.inner.clear()

    async def aclear(self) -> None:
        await self.inner.aclear()


class TokenfoldCallbackHandler(BaseCallbackHandler):
    """Pass as on_receipt to update a caller-owned run metadata dict, never a remote service."""

    def __init__(self, metadata: dict[str, object]) -> None:
        self._metadata = metadata
        self._lock = Lock()
        self._totals = dict(receipts=0, counted=0, tokens_before=0, tokens_after=0)

    def __call__(self, decision: Decision[str]) -> None:
        before, after = decision.tokens_before, decision.tokens_after
        with self._lock:
            self._totals["receipts"] += 1
            if type(before) is int and type(after) is int:
                self._totals["counted"] += 1
                self._totals["tokens_before"] += before
                self._totals["tokens_after"] += after
            self._metadata["tokenfold"] = self._totals.copy()
