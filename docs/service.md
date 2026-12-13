# Run Tokenfold as a user service

For Docker or Podman, see [Manage a local container service](container.md#manage-a-local-container-service).
Without `--runtime`, use [Linux systemd](#linux-systemd), the
[macOS LaunchAgent](#macos-launchagent), or [Windows Task Scheduler](#windows-task-scheduler).

## Windows Task Scheduler

The Windows backend is under qualification. It uses the current interactive
user's logon task, not a machine-wide service. No saved password or elevated
task is required. Install the matching native CLI and proxy under your local
profile or Program Files. Use trusted, absolute local paths without links,
environment substitutions or reparse points.

```powershell
tokenfold service ensure --proxy "$HOME\.local\bin\tokenfold-proxy.exe" --config "$HOME\.config\tokenfold\tokenfold.toml"
tokenfold service status --json
```

Use a dedicated config with one explicit `[proxy].upstream`. The service
binds to `127.0.0.1:8787`, ignores ambient proxy settings and uses stateless
mode with in-memory retrieval. It does not join agent launch sessions.
The supervisor retries once if a ready proxy exits abnormally. A running
task does not prove HTTP readiness; check the listener separately.

`install` takes the same paths and registers without starting. `ensure`
starts the task if necessary. Use `ensure --installed-only` to refuse a
missing task. `start`, `stop`, `restart`, `status` and `uninstall` need no
paths. Stopping leaves the logon trigger installed. Uninstall before editing
the config or replacing the binaries: the service pins all three files by
SHA-256. Use the same CLI location for all operations.

The CLI keeps an owner-only `Tokenfold.Service.v1.json` in the Windows
Local AppData known folder. If registration fails, keep that file for
inspection and retry or uninstall. The CLI refuses a mismatched task rather
than replacing or deleting it. Uninstall removes the verified task and its
manifest, not the proxy, configuration or lock file.

## macOS LaunchAgent

The macOS backend is under qualification. Use a non-root GUI login with a
local home under `/Users`. Install the native proxy and config as ordinary
files in trusted directories, then run:

```sh
tokenfold service ensure --proxy "$HOME/.local/bin/tokenfold-proxy" \
  --config "$HOME/.config/tokenfold/tokenfold.toml"
tokenfold service status --json
```

`install` takes the same paths but only creates the login definition.
`ensure` starts it as needed; `ensure --installed-only` refuses a missing
definition. Use `start`, `restart`, or `stop` without paths. Stopping leaves
the next-login definition intact. `uninstall` unloads the verified job and
removes only `~/Library/LaunchAgents/io.github.snchimata.tokenfold.plist`.
The proxy listens on `127.0.0.1:8787`. The manager restarts it on failure.
An active job is not proof of HTTP readiness. If startup fails, check
`status` before retrying; the installed definition may remain.

Use absolute paths without aliases, symlinks, hard links, control characters,
`&`, `<` or `>`. The proxy and configuration must belong to you or root and
must not be writable by other users. Extended ACLs on these files or their
immediate directories are refused. Changed definitions, launchd overrides
and unrecognized manager state stop the operation. The CLI never changes
external overrides or replaces another job. Claude service profiles remain
Linux-only.

## Linux systemd

`tokenfold service` manages one `tokenfold.service` in your existing systemd
user manager. It does not require `sudo` or install a system-wide unit. Both
the CLI and a native `tokenfold-proxy` must already be installed. Use absolute
paths to a trusted proxy executable and a trusted host configuration:

```sh
tokenfold service install --proxy "$HOME/.local/bin/tokenfold-proxy" \
  --config "$HOME/.config/tokenfold/tokenfold.toml"
tokenfold service start
tokenfold service status --json
```

`install` enables startup with your user manager but doesn't start the proxy.
`ensure` takes the same arguments, installs if necessary, and starts the
service if it's not already active. `restart` and `stop` act on the installed
service. `uninstall` stops it and removes only Tokenfold's unit and enable link;
it leaves the proxy binary, configuration, and data alone. To change the
executable or configuration path, uninstall and install again.

The unit binds **`127.0.0.1:8787`** regardless of `[proxy].bind` in your
configuration. Choose a configuration intended for that listener and make
sure the port is free. Tokenfold doesn't save credentials into the unit, read
the service journal for status, or enable lingering after logout. The unit
uses `Restart=on-failure`; your user manager governs availability at login
and logout. Manager state is not an HTTP readiness check. Check the proxy
listener before routing clients.

The unit and enable link live in `systemd/user` under your absolute
`XDG_CONFIG_HOME` (or `$HOME/.config`). Use the same config root as your
systemd user manager. Tokenfold won't replace an edited unit, an unrelated
unit with the same name, a foreign enable link, or a unit with drop-ins.
Executable and configuration paths may contain spaces but must not contain
quotes, backslashes, `%`, `$`, or control characters. If systemd doesn't load
the exact installed path or reports a stale definition, Tokenfold refuses to operate it.

The Linux backend requires `/usr/bin/systemctl`.
The automated unit tests use a fake manager. In a separate offline Ubuntu guest with systemd 255,
Claude Code 2.1.178 and Copilot CLI 1.0.110 each started their matching
service and reused its healthy process on a second startup. This does not
qualify logout behavior or restart timing on other hosts.

## Apply new settings without abandoning a short stream

Edit the trusted file passed to `service install --config` in place, then run:

```sh
tokenfold service restart
tokenfold-proxy --healthcheck --bind 127.0.0.1:8787
```

The old process stops accepting connections and gives active requests time
to finish. Its `[proxy].shutdown_timeout_secs` (default 10 seconds) applies
to this restart, not the value in the new file. Past that deadline the proxy
can terminate an unfinished stream. The service manager may impose a shorter
deadline. For longer streams, wait for them to finish before restarting.
Expect a gap in availability until the replacement is ready. If startup
fails, restore the previous file, restart and recheck health.

Restart rereads configuration and clears process-local state, including the
response cache and spend counters. It does not rewrite the environment or
expose an HTTP reload endpoint. For a single request, use
`X-TokenFold-Preset` or `X-TokenFold-Target-Tokens` instead of restarting;
the proxy strips these controls before forwarding.

## Opt in to a persistent Claude Code profile

Use the same trusted absolute proxy and config paths as above. The normal
Tokenfold data root (set by `TOKENFOLD_DATA_DIR` or chosen from your user data
directory) must already exist as an ordinary directory owned by you and not
writable by others.

```sh
tokenfold service ensure --profile claude \
  --proxy "$HOME/.local/bin/tokenfold-proxy" \
  --config "$HOME/.config/tokenfold/tokenfold.toml"
tokenfold launch claude --service-profile claude
```

This profile uses the same one managed unit, but pins the balanced preset,
Claude client accounting and the HTTPS Anthropic origin. Use matching
Tokenfold CLI and proxy builds. The profile keeps its run registry and
default state under the private `services/claude` subdirectory of
your normal Tokenfold data root; normal launch discovery does not search it.
Use the same normal data root when managing or joining the profile. Uninstall
does not remove profile data. Changing between a standalone unit and this
profile requires uninstalling the existing unit first. If you installed an
earlier pre-release Claude profile, uninstall it before running the new
`ensure` command. This keeps its existing profile data.

If an earlier build left the profile's `services/claude/run` directory
group-writable, stop the service before moving that directory aside to an
unused sibling path. Do this only for the known, user-owned profile registry,
not a symlink or an unfamiliar path. Leave all other profile data in place.
The next `service ensure --profile claude` creates a private registry.

The upstream exchange defaults to 660 seconds, as in a launcher-owned Claude
proxy. An explicit timeout in trusted configuration or the service environment
still applies; a nondefault timeout prevents warm reuse.

An explicit warm launch adopts the existing service configuration, checks that
the manager's PID owns the live registered loopback proxy, and never starts a
fallback. It refuses a stopped or not-yet-ready service, a different manager
unit or data root, or a proxy whose reuse settings differ. Custom route
credentials, gateway/TLS options, and explicit attempt/receipt logs are not
supported for warm reuse. The service still uses existing native proxy
admission, and Claude continues to supply its own provider credentials. Restart
the managed service after trusted config changes. The launcher never starts,
restarts, or stops it; `service ensure` reports manager state, not readiness.

This profile supports Claude Code only, not Codex, custom `--upstream`,
`--config`, `--stateless`, or a different `TOKENFOLD_PORT` on warm launch.
`--dry-run` previews routing without accessing the manager. The isolated
profile subdirectory is not a supported substitute for selecting the service
with `--service-profile`.

### Linux lifecycle qualification

The opt-in `named-client-loopback` CI job exercises install, start, stop,
uninstall, profile ensure, repeat ensure and restart against a temporary
systemd user manager. It requires both an explicit restart and recovery
after process termination to reach profile health within 10 seconds. Claude
Code must stream through the recovered proxy without changing its manager
PID. The HTTPS origin is a local fixture inside a network namespace with
only loopback. This checks warm join, not provider access or live quality.

## Optional Claude Code startup plugin (Linux only)

Install this separate plugin only if you want **each new Claude Code session
to start the service even after a manual stop**. It does not route Claude,
wait for proxy readiness, or run on resume, clear, or compaction. Disable the
plugin before stopping the service if you want it to stay stopped.

The hook uses trusted binaries at `/usr/local/bin/tokenfold` and
`/usr/local/bin/tokenfold-proxy`, not project PATH entries. First provision
the matching unit yourself. From a trusted Tokenfold checkout, run:

```sh
/usr/local/bin/tokenfold service ensure --profile claude \
  --proxy /usr/local/bin/tokenfold-proxy \
  --config "$HOME/.config/tokenfold/tokenfold.toml"
claude plugin marketplace add ./
claude plugin install tokenfold-agent-hooks@tokenfold-local
```

Skip the marketplace step if already registered. The hook calls
`service ensure --quiet --installed-only` with the same profile and paths.
Missing, disabled or mismatched units are refused, not installed or enabled.
Quiet mode suppresses successful human output only; explicit JSON and
errors remain visible. The manual savings plugin does not include this hook.

## Optional GitHub Copilot CLI startup plugin (Linux only)

Use this **instead of** the Claude hook for a standalone service. It does
not set a provider or route Copilot traffic. It can start a manually stopped
unit at session start. Disable the plugin first to keep the service stopped.

From a trusted checkout with trusted binaries and configuration, run:

```sh
/usr/local/bin/tokenfold service install \
  --proxy /usr/local/bin/tokenfold-proxy \
  --config "$HOME/.config/tokenfold/tokenfold.toml"
copilot plugin marketplace add "$PWD"
copilot plugin install tokenfold-copilot-hooks@tokenfold-copilot-local
```

Copilot CLI 1.0.110 loads local marketplace files directly. Keep this
checkout trusted and review changes before starting another session.
The hook runs `service ensure --quiet --installed-only` with the paths above.
It refuses to replace a Claude-profile unit or install a missing one.
Copilot CLI 1.0.110 dispatched the hook in two offline sessions against a
loopback test endpoint. This checks startup, not authenticated provider
routing or token savings.
