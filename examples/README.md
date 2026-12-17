# Tokenfold examples

Try the same [30-record API response](api_response.json) in Python or Node.js.
Both examples run locally after installation. They need no provider key, model or proxy.

## Run a quickstart

Start in the repository root. If you copy an example into your own project,
keep [api_response.json](api_response.json) and [openai_payload.json](openai_payload.json)
beside the script.

### Python

Use a virtual environment with CPython 3.11 or later.

```sh
python -m pip install tokenfold==0.7.0
python examples/quickstart.py
```

[Python source](quickstart.py) · [Interactive notebook](quickstart.ipynb)

### Node.js

Use Node.js 22 or later. Install locally with optional dependencies enabled so
the SDK can load the native addon. A global CLI install is not enough.

```sh
npm install --prefix examples --no-save --package-lock=false tokenfold@0.7.0
node examples/quickstart.mjs
```

[Node.js source](quickstart.mjs)

## Read the result

The first request stays at **229 tokens**. It has no eligible tool result.
The next three results compare ways to handle the same JSON document:

| Mode | Local tokens | What your application gets |
| --- | ---: | --- |
| Observe | 3,812 | The original string, unchanged |
| Default | 2,366 | Ordinary JSON with unnecessary whitespace removed |
| Explicit folding | 1,855 | A shorter representation that requires `restore` before parsing |

Both scripts check every parsed value against the original. These are local
document counts, not whole-request measurements or provider billing.

## Try another workflow

| Goal | Start here |
| --- | --- |
| Inspect JSON from the terminal | With the [CLI installed](../README.md#quick-start), run `tokenfold inspect examples/api_response.json --format json --receipt-format text`. Look for `saved_tokens: 1446`. |
| Embed Rust | With the [pinned toolchain](../rust-toolchain.toml), run `cargo run --locked -p tokenfold-core --example quickstart` from this checkout. [Source](quickstart.rs) |
| Enforce a token budget | [Python](sdk_fit.py) or [Node.js](sdk_fit.mjs) |
| Pass context between agents | [Shared context](shared_context.py) with one optional framework |
| Fold logs and recover the original | [Step-by-step CLI examples](../docs/examples/agent-output.md) |
| Measure two full requests | [Replay against a local test server](../docs/examples/terminal.md) |

[Documentation](../docs/README.md) · [SDK migration](../docs/sdk-migration.md)
