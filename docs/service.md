# Run Tokenfold as a Linux user service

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

This command currently requires Linux and `/usr/bin/systemctl`. macOS,
Windows, and container service managers are not supported. The local tests
exercise file ownership and lifecycle with a fake manager; they do not qualify
real service startup, logout behavior, or restart timing on a host.
