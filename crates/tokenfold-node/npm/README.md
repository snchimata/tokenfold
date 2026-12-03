# Tokenfold native addon

This platform-specific package supplies the native Node-API addon for the
[Tokenfold](https://www.npmjs.com/package/tokenfold) SDK. It is selected
automatically for supported platforms when optional dependencies are enabled;
applications should install the root package rather than importing the addon.

```sh
npm install tokenfold
```

The SDK fits text, JSON, grouped context and provider-shaped requests to an input
token budget using an in-process Rust engine. Base fitting does not download a
model or send requests. Experimental Select requires a separately approved
runtime and per-fit consent; it is not bundled in this addon.

Node.js 22 or newer is required. Native addon targets are Linux GNU x64/arm64,
macOS x64/arm64 and Windows x64. Browser and Linux musl addons are not supported.
The matching addon and SDK versions must agree; a missing or mismatched addon
raises an installation error instead of falling back to a CLI.

[SDK documentation](https://github.com/snchimata/tokenfold) · [Migration and Select setup](https://github.com/snchimata/tokenfold/blob/main/docs/sdk-migration.md) · [Apache-2.0 license](https://github.com/snchimata/tokenfold/blob/main/LICENSE)
