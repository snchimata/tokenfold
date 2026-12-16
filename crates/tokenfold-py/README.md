# Tokenfold for Python

**Shrink tool results before they enter the conversation.** Prepare data locally,
check the token counts and send the result through your existing client.
The Rust engine runs in process without a model or a separate server.

[Supported formats](https://github.com/snchimata/tokenfold#what-can-tokenfold-compress) |
[Benchmarks and limits](https://github.com/snchimata/tokenfold#benchmark-highlights)

## Quick start

In a CPython 3.11+ virtual environment:

```sh
python -m pip install tokenfold
```

Prepare a JSON value with a token budget and check that it round-trips:

```python
import json
from tokenfold import prepare, restore

value = {"answer": 42}
decision = prepare(value, target_tokens=32, require_target=True)
assert json.loads(restore(decision.output)) == value
```

The base package does not call a provider, launch the CLI, or download models.
For optional local passage ranking, [Select v3](https://github.com/snchimata/tokenfold/blob/main/docs/benchmarks/select-v3.md)
requires Python 3.12+, a separately provisioned worker and model weights.
Installing `tokenfold[select]` adds the runtime, not the model.

Linux builds keep the glibc wheels and produce separate `musllinux_1_2` wheels
for x64 and arm64, using the same CPython 3.11 stable ABI.
`prepare_request(body, protocol="openai_chat")` changes only eligible tool text;
it does not send the request. `wrap(client)` returns a new provider client of the
same type for covered OpenAI and Anthropic methods.

Lossless JSON is the default. A required budget that cannot be verified raises
`BudgetError` before releasing an output. Counts are local, not billed usage.
Use `tokenfold.lowlevel` for detection, local counts, and report parsing.
The SDK does not read config files by default. Use `Tokenfold.from_config()`
to opt in to CLI config discovery, or pass a specific TOML path. This does not
enable storage.

With `Tokenfold(store=True, namespace=...)`, use `save`, `load`, `keys`, and
`delete` to pass exact local context to another process using the same store
and namespace.

See the [raw Gemini JSON example](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md#prepare-explicit-gemini-requests),
the [migration guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md)
or the [legacy fit API guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration-0.6.md).

## Optional agent tools

Install the extra that matches your framework. Import the adapter explicitly;
the base package does not load a framework or configure tracing.
For a gateway, see [LiteLLM integration](https://github.com/snchimata/tokenfold/blob/main/docs/integrations/litellm.md).

| Extra | Import from | Entry point |
| --- | --- | --- |
| `tokenfold[agno]` | `tokenfold.integrations.agno` | `prepare_messages(messages)` or `wrap_model(model)` |
| `tokenfold[strands]` | `tokenfold.integrations.strands` | `TokenfoldHookProvider()` in agent hooks **or** `TokenfoldModel(model)` |
| `tokenfold[crewai]` | `tokenfold.integrations.crewai` | `prepare_tools(tools)` for stock `@tool` functions |
| `tokenfold[autogen]` | `tokenfold.integrations.autogen` | `prepare_tools(tools)` for AutoGen Core `FunctionTool` |

```python
from tokenfold.integrations.crewai import prepare_tools

prepared = prepare_tools(tools)  # give the returned list to your agent
```

Adapters only adopt positive token savings from JSON whitespace removal in
string tool results. They do not rewrite native objects or tool schemas.
If Tokenfold reports applied secret redaction, preparation raises a value
error rather than forwarding the original. Pass `on_receipt=callback` to
receive adopted decisions with the output text removed. CrewAI direct-answer
and usage-limited tools are left untouched. Use one adapter per boundary;
these are in-process wrappers, not a format for serializing tools.

For Strands, choose the hook to compact new results after execution, or the
model wrapper to keep stored history intact. The wrapper prepares eligible
adjacent call/result pairs again on later outbound requests so prior results
stay compact. Only the final result message can emit receipts; replaying
earlier pairs does not count them again. Token counting and explicitly
requested summaries use the same prepared history without emitting extra
receipts. Tokenfold does not initiate summaries. Retrieval results remain
unchanged so the model can see the original content.

## Optional LangChain integration

Install `tokenfold[langchain]` for LangChain Core (>=1.9.4).

```python
from tokenfold.integrations.langchain import TokenfoldChatModel, TokenfoldCallbackHandler

metadata = {}
wrapped = TokenfoldChatModel(llm, on_receipt=TokenfoldCallbackHandler(metadata))
```

The wrapper prepares successful JSON tool messages before invocation or streaming.
Only whitespace changes with positive token savings are adopted. Detected secret redactions raise ValueError instead of forwarding the original. The handler
writes numeric totals to local metadata; it does not enable LangSmith tracing.
Alternatively, use `prepare_tools(tools)` on stock tools, or `tokenfold_node`
with LangGraph MessagesState to replace only messages with IDs.
`TokenfoldChatMessageHistory(inner)` prepares read views at 1024 tokens and
keeps the latest human-led turn unchanged. Writes retain the original messages.

`TokenfoldDocumentCompressor()` keeps all documents. Setting `top_k` explicitly
opts into lossy local BM25 ranking. Use `compress_documents_with_receipt(docs, query)`
for the documents and zero-based kept/dropped positions. Ranking rejects sensitive
inputs and limits the query to 4096 bytes and the corpus to 10,000 documents
and 8 MiB of text.
