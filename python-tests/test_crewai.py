"""Execute actual CrewAI tools without creating an agent or calling a provider."""

import asyncio
from importlib.util import find_spec
import json

import pytest


@pytest.fixture
def crew(monkeypatch, tmp_path):
    if find_spec("crewai") is None:
        pytest.skip("install tokenfold[crewai]")
    monkeypatch.setenv("CREWAI_DISABLE_TELEMETRY", "true")
    monkeypatch.setenv("CREWAI_TRACING_ENABLED", "false")
    monkeypatch.setenv("OTEL_SDK_DISABLED", "true")
    monkeypatch.setenv("CREWAI_STORAGE_DIR", str(tmp_path))
    from crewai.tools import tool
    from tokenfold.integrations.crewai import prepare_tools
    return tool, prepare_tools


def test_stock_tools_preserve_schema_errors_and_non_text_results(crew):
    tool, prepare_tools = crew
    calls = []
    receipts = []
    data = {"parts": list(range(40))}
    text = json.dumps(data, indent=4)

    @tool("inventory")
    def lookup(key: str) -> str:
        """Look up inventory."""
        calls.append(key)
        if not key:
            raise LookupError("missing")
        return text

    @tool("async_inventory")
    async def async_lookup() -> str:
        """Look up inventory asynchronously."""
        return text

    @tool("raw")
    def raw() -> dict:
        """Return a structured value."""
        return data

    prepared, async_tool, native = prepare_tools([lookup, async_lookup, raw], on_receipt=receipts.append)
    assert prepared is not lookup and prepared.args_schema is lookup.args_schema
    assert prepared.description == lookup.description
    result = prepared.run(key="bolts")
    assert len(result) < len(text) and json.loads(result) == data
    assert asyncio.run(async_tool.arun()) == result
    assert native.run() is data
    with pytest.raises(LookupError, match="missing"):
        prepared.run(key="")
    assert calls == ["bolts", ""] and lookup.current_usage_count == 0
    assert len(receipts) == 2 and all(d.output == "" for d in receipts)


def test_protected_direct_and_limited_tools_are_never_copied(crew):
    tool, prepare_tools = crew

    @tool("Read")
    def read() -> str:
        """Read a file."""
        raise AssertionError("never called")

    tools = [read, read.model_copy(update={"name": "direct", "result_as_answer": True}),
             read.model_copy(update={"name": "limited", "max_usage_count": 1}), object()]
    assert all(a is b for a, b in zip(tools, prepare_tools(tools), strict=True))
