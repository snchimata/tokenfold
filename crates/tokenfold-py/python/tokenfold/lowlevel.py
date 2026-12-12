"""Local text tools and the versioned compression report reader."""

import json
from typing import Literal

from . import _native
from ._native import CompressionReport
from ._sdk import InputError, TokenfoldError, _wire
from .accounting import TokenCount
from .errors import InvalidInputError, TokenFoldError

Encoding = Literal["o200k_base", "cl100k_base"]
__all__ = ["CompressionReport", "Encoding", "TokenCount", "count", "detect", "parse_report"]


def detect(text_or_bytes: str | bytes) -> str:
    try:
        return _native.detect(text_or_bytes)
    except InvalidInputError:
        raise InputError("bad_option", "detector input must be valid text or bytes") from None


def count(text: str, *, encoding: Encoding = "o200k_base") -> TokenCount:
    if not isinstance(text, str) or type(encoding) is not str or encoding not in ("o200k_base", "cl100k_base"):
        raise InputError("bad_option", "count needs text and a supported local encoding")
    wire = _wire(text, "bad_option")
    try:
        raw = _native.count("encoding", encoding, "text", "rendered_text", wire)
        return TokenCount(**json.loads(raw))
    except TokenFoldError:
        raise TokenfoldError("internal", "native count failed") from None


def parse_report(data: str | bytes) -> CompressionReport:
    try:
        if isinstance(data, str):
            data = str.encode(data, "utf-8")
        if isinstance(data, bytes):
            return _native.parse_report(data)
    except (InvalidInputError, UnicodeError):
        pass
    raise InputError("bad_option", "not a supported compression report")
