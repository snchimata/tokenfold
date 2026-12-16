# Platform support

This matrix describes the build targets and installed SDK checks. It is not a
claim that every development commit is published. Download only matching
executables and packages from the release you intend to install.

| Platform | CLI/proxy release archive | Native Python and Node SDK artifacts |
| --- | --- | --- |
| Windows x86-64 | MSVC | Windows x86-64 |
| macOS Intel x86-64 | Darwin x86-64 | Darwin x86-64 |
| macOS Apple Silicon | Darwin arm64 | Darwin arm64 |
| Linux x86-64 | Static musl | GNU/glibc builds and separate musl builds |
| Linux arm64 | Static musl | GNU/glibc builds and separate musl builds |

- The Python SDK builds for CPython's 3.11 stable ABI and requires Python
  3.11 or later. The Node SDK requires Node 22 or later. Installed-artifact
  CI exercises CPython 3.11 and 3.13, Node 22 and 24, and Alpine/musl for both
  Linux architectures. Those are tested runtime pairs, not vendor OS end-of-life
  promises.
- The Node SDK does not fall back to a CLI binary when the native addon is
  missing. Match Node's architecture and, on Linux, the host libc. Match the
  Python wheel to the interpreter architecture and OS.
- Unix-domain sockets require Unix. Windows uses the TCP listener. A container
  or AppImage is a different distribution path from a wheel or Node addon;
  passing one path does not qualify another.

See the [team deployment guide](deployment.md) for native and container setup.

Sources: [SDK installed-artifact workflow](../.github/workflows/sdk-artifacts.yml),
[musl SDK workflow](../.github/workflows/sdk-musl.yml), and
[release workflow](../.github/workflows/release.yml).

## Native installer rehearsal

A manual Release workflow run executes both installers against same-run
archives on the five native targets. It verifies the archive and both binary
digests, runs the installed pair, and checks that reinstalling the exact
version preserves its bytes and timestamps. Using a new version directory
rather than overwriting an older installation leaves the previous version
available; the offline upgrade contract verifies this with fixture archives.

For 0.7 candidates, the manual workflow also downloads the published 0.6.2 CLI
for each native target, checks it against the pinned SHA-256 before execution,
and rehearses an upgrade in a separate temporary directory. A development
build still reporting 0.6.2 supplies no upgrade evidence.

On a supported native host, the offline rehearsal can also seed a published
older CLI whose SHA-256 you have verified independently:

```sh
python scripts/smoke-native-install.py artifact TARGET --previous STABLE_TAG PRIOR_CLI SHA256
```

Run it with the current same-run artifacts and an older stable tag. It checks
that a bad archive checksum, upgrade, and reinstall all preserve the old CLI
and private test state. The older CLI also stores a synthetic JSON payload.
The new CLI must refuse a different namespace without returning data, then
restore the exact bytes in the original namespace. The older CLI must still
read those bytes after the upgrade. This rehearsal uses a temporary store.

Downloads and attestation are still stubbed. This does not qualify registry
installation, real release provenance, or upgrades of a tagged candidate.

## Compact Linux container rehearsal

The manual Release workflow has an off-by-default **compact_musl** input.
It enables exact compact tokenizer tables and a size-focused build profile
for the two Linux musl CLI/proxy archives only. The container jobs use those
same-run archives and test the resulting images on native AMD64 and ARM64,
including the existing 25,000,000-byte limit. Tagged releases, SDK artifacts,
and other platforms keep their normal builds. This input does not publish
images or qualify the normal release profile.

## Explicit CLI updates

`tokenfold update` and `tokenfold update --dry-run` inspect the local install
and print a plan without starting a subprocess. There is no background check.
Run `tokenfold update --check` to ask the detected channel for its latest
stable version. Only `tokenfold update --yes` authorizes an install. Add
`--json` for the channel, plan, versions and status. Use a trusted PATH,
package manager configuration, environment and registry.

- Cargo: checks crates.io for `tokenfold-cli`, then uses `cargo install`
  with the exact version, lockfile and detected install root. This does
  not update a separately installed `tokenfold-proxy`.
- Global npm: queries `tokenfold@latest` and installs the exact version
  under the detected prefix without lifecycle scripts. Use your project
  package manager for a local dependency. On Windows this needs the npm CLI
  bundled alongside Node.
- Versioned CLI/proxy pair: checks the latest GitHub release with `gh`.
  Supply a trusted local copy of the release installer, for example
  `tokenfold update --yes --installer /absolute/path/install.sh` (on Windows,
  an absolute path to `install.ps1`). This runs the supplied script as you:
  verify its provenance first. The installer verifies the archive and puts
  both executables in a new version directory. Change PATH yourself after
  checking the result; the old pair is not removed.

Unknown layouts, including a checkout, are not upgraded. The Python wheel
does not own a CLI executable: upgrade the SDK separately with pip in its
own environment. For an AppImage use the AppImage update mechanism.

## Standalone dependency licenses

Each `tokenfold-sboms.tar.gz` bundle contains one CycloneDX inventory per
target and standalone executable. In `index.json`, `third_party_licenses`
lists the external Cargo packages, their declared license choices or SPDX
expressions, and the inventory files where they appear. An empty `declared`
list means the inventory did not declare a license; it does not mean the
package is unrestricted. The release stager checks the report against the
bundled inventories before staging downloads. The SBOM job matches these
rows to locked crates.io sources and stops for review if a packaged filename
starts with `NOTICE` (case insensitive), including nested files. This does not
detect attribution requirements embedded in other files or upstream-only notices.

This reports declarations for standalone CLI and proxy Cargo dependencies,
not legal clearance, package-specific notices, or a Python/Node dependency
inventory. Consult the original licenses and notices for redistributing a
package or its assets.
