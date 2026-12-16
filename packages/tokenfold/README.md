# Tokenfold for Node.js

**Shrink tool results before they enter the conversation.** Prepare data locally,
check the token counts and send the result through your existing client.
The Rust engine runs in process without a model or a separate server.

[Supported formats](https://github.com/snchimata/tokenfold#what-can-tokenfold-compress) |
[Benchmarks and limits](https://github.com/snchimata/tokenfold#benchmark-highlights)

This branch implements the native SDK for Node 22+. Use the packed SDK and its
matching platform addon together. A missing addon fails the import; the SDK does
not launch the CLI, start a proxy, or require Python.

```js
import { prepare } from 'tokenfold';

const decision = await prepare({ answer: 42 }, { targetTokens: 32, requireTarget: true });
console.log(decision.output);
```

Use `prepareRequest(body, { protocol: 'openai_chat' })` to prepare provider tool
text before sending, or `mode: 'observe'` to keep the original and inspect
projected savings. A required limit needs an exact local count; an unmet or
unknown limit raises `BudgetError` without an output. Local counts are not billed
usage.

The SDK does not read config files by default. Use `Tokenfold.fromConfig()`
to opt in to CLI config discovery, or `Tokenfold.fromConfig('tokenfold.toml')`
to use a specific file. This does not enable storage.

`tokenfold/lowlevel` exposes `detect`, `count`, and `parseReport`. The npm CLI
still ships as the `tokenfold` executable; `tokenfold/cli` is not a JS import.
Linux x64 and arm64 use distinct native packages for glibc and musl. On Alpine,
the SDK loads the matching `@tokenfold/native-linux-*-musl` addon; it never
falls back to a glibc addon or the CLI.

With `new Tokenfold({ store: true, namespace })`, use the async `save`,
`load`, `keys`, and `delete` methods to pass exact local context to another
process using the same store and namespace.

See the [migration guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md)
or [legacy notes](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration-0.6.md).
