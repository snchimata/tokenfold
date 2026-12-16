# tokenfold-cli

Inspect logs and JSON locally before sending them to a model.

```sh
cargo install tokenfold-cli --locked
tokenfold inspect path/to/your.log --receipt-format text
```

The receipt shows local token counts, not provider billing. To launch
Claude Code or Codex, install the matching `tokenfold-proxy` too.

[Tokenfold](https://github.com/snchimata/tokenfold) | [Documentation](https://github.com/snchimata/tokenfold/blob/main/docs/agent-handbook.md)
