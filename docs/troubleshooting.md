# Troubleshooting

Start with the exact versions of the CLI, proxy, and native SDK you installed.
If a report or log is needed, review it for local paths, identifiers, and
sensitive content before sharing it.

| Symptom | Likely cause and action |
| --- | --- |
| CLI cannot find a verified local proxy | Run `tokenfold --json doctor` to check the discovered run records and config. Probe an already running TCP proxy with `tokenfold-proxy --healthcheck --bind 127.0.0.1:8787`, replacing the port with its real bound port. The probe does not start a proxy or contact a provider. Stateless and Unix-socket proxies are not returned by TCP discovery. |
| The proxy returns 401, 403, or 421 | Check the proxy token header, control-route Origin or Fetch Metadata, and the Host allowlist. Do not fix token errors by moving a proxy token to provider `Authorization` or disabling authentication. |
| A request receives 413 or compression is skipped on a large body | The body ceiling and the compression admission threshold are separate. Check the actual body size, report reason and trusted [size settings](configuration.md#compression-size-thresholds); do not enlarge both limits blindly. |
| A separate client reports a provider TLS or routing error | Verify the trusted upstream URI, CA bundle, and ambient HTTP proxy settings. A passing local health check does not test provider connectivity or TLS trust. |
| A retrieval or handoff key cannot be found | Check the configured namespace, store, age and retention. A marker or key is not permission to retrieve an original from another namespace. Return to the original source if the entry is expired or gone. |
| Node cannot load its native addon or pip cannot find a wheel | Check runtime floor, architecture, OS, GNU versus musl on Linux, and matching package versions in the [platform matrix](platform-support.md). The native Node API does not silently fall back to the CLI. |
| A Unix socket path is refused | Use an absolute path in a private run directory. [Socket rules](configuration.md#unix-socket-proxy) explain ownership, stale sockets, and safe cleanup. |

See the [security model](security-model.md) before exposing a proxy or sharing
retained originals.
