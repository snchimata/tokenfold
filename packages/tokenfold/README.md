# Tokenfold for Node.js

**Shrink tool results before they enter the conversation.** Prepare data locally,
check the token counts and send the result through your existing client.
The Rust engine runs in process without a model or a separate server.

[Supported formats](https://github.com/snchimata/tokenfold#what-can-tokenfold-compress) |
[Benchmarks and limits](https://github.com/snchimata/tokenfold#benchmark-highlights)

## Quick start

Use Node.js 22+ with optional dependencies enabled so npm installs the matching native addon.

```sh
npm install --save-exact tokenfold
```

Run this as an ES module (`.mjs`). No CLI process, proxy or Python required.

```js
import { prepare } from 'tokenfold';

const decision = await prepare(
  { answer: 42 },
  { targetTokens: 32, requireTarget: true }
);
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

See the [raw Gemini JSON example](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md#prepare-explicit-gemini-requests),
the [migration guide](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md)
or [legacy notes](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration-0.6.md).

## CLI and agent sessions

Run `npx tokenfold inspect path/to/your.log --receipt-format text` to see
local savings. [Claude Code and Codex sessions](https://github.com/snchimata/tokenfold#run-with-claude-code-or-codex)
need both the CLI and the matching proxy. Neither is required for the SDK.
