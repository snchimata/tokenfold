# Tokenfold CLI

**Inspect and compress LLM context from your terminal, with token accounting and safety reports.**

`tokenfold-cli` brings Tokenfold's Rust compression engine to files, stdin,
coding agents and MCP. It supports structured JSON, provider-shaped payloads,
logs, diffs and command output. Tokenfold runs locally; it does not send your
data to a model provider.

[Install](#install) · [Quick start](#quick-start) · [Coding agents](#coding-agents-and-mcp) · [Safety](#safety-and-accounting) · [Documentation](#documentation)

## Install

```sh
cargo install tokenfold-cli
```

The Node.js package also provides the CLI and SDK:

```sh
npm install tokenfold
```

npm installs a platform-specific CLI package automatically when optional
dependencies are enabled. For a standalone executable, see the checksummed
[GitHub releases](https://github.com/snchimata/tokenfold/releases); verify the
adjacent SHA-256 file. Release binaries are checksummed, not signed.

## Quick start

```sh
tokenfold inspect payload.json --format json
tokenfold compress payload.json --format json --output payload.compact.json
```

`inspect` previews the report; `compress` writes the result. Check the receipt
and validate the representation before sending anything to a model. Compression
ratios depend on the input and are not a guarantee of downstream answer quality.

## Coding agents and MCP

Run `tokenfold mcp serve` for the stdio MCP server, or use `tokenfold init` and
`tokenfold doctor` for supported agent setup. The server exposes compression,
inspection, retrieval and statistics tools. See the
[configuration guide](https://github.com/snchimata/tokenfold/blob/main/docs/configuration.md)
for host-specific setup and authorization boundaries.

## Safety and accounting

Reports distinguish exact local token counts from estimates; provider framing
and billing are not established by local tokenizer counts. Secret redaction and
protected-content checks apply to the compression pipeline. Recoverable JSON
pruning is opt-in and stores omitted rows before emitting retrieval markers;
preview is not a storage transaction. Experimental Select requires explicit
runtime approval and consent, and remains unqualified.

## Documentation

[Full overview and examples](https://github.com/snchimata/tokenfold) · [CLI configuration](https://github.com/snchimata/tokenfold/blob/main/docs/configuration.md) · [Rust API](https://docs.rs/tokenfold-core) · [Apache-2.0 license](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
