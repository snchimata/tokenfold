# tokenfold-proxy

Route eligible tool results through a local HTTP proxy before they reach
your configured provider.

```sh
cargo install tokenfold-proxy --locked
tokenfold-proxy --upstream https://api.openai.com
```

The default listener is `127.0.0.1:8787`. Point an OpenAI-compatible client
at `http://127.0.0.1:8787/v1`. Use only a trusted upstream: the proxy forwards
your provider credentials. The proxy is not required for in-process SDK use.

[Tokenfold](https://github.com/snchimata/tokenfold) | [Documentation](https://github.com/snchimata/tokenfold/blob/main/docs/agent-handbook.md)
