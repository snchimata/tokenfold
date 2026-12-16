"""Accept only JSON whitespace savings for successful tool results."""

import re
from dataclasses import replace

from .._sdk import InputError, prepare

_PARTS = re.compile(r'"(?:[^"\\]|\\.)*"|[ \t\r\n]+')
_PROTECTED = {
    "read", "edit", "write", "multiedit", "notebookedit",
    "retrieve", "tokenfold_retrieve", "mcp__tokenfold__tokenfold_retrieve",
}


def _compact(text):
    return _PARTS.sub(lambda m: m[0] if m[0].startswith('"') else "", text)


def prepare_tool_result(text: str, *, on_receipt=None) -> str:
    if not text.lstrip().startswith(("{", "[")):
        return text
    try:
        decision = prepare(text, format="json", fidelity="lossless", representation="json")
    except InputError:
        return text
    if any(step["id"] == "secret_redaction" and step["status"] == "applied"
           for step in decision.receipt.get("transforms", [])):
        raise ValueError("Sensitive tool result refused")
    if not decision.changed or not decision.saved or decision.saved < 0:
        return text
    if _compact(text) != _compact(decision.output):
        return text
    if on_receipt is not None:
        on_receipt(replace(decision, output=""))
    return decision.output
