"""W7 qualification of the proxy's default deadline against a named native Claude.

Pass absolute paths to a test-built tokenfold (with its sibling proxy) and native Claude.
The synthetic provider holds a single SSE response open for 602 seconds. The proxy
uses its default deadline and the Claude API deadline is set explicitly. Use
--seconds 1 for a smoke only. Add --mcp to require the launcher-provided retrieval tool.
--project-settings verifies file-only routing and byte-exact restoration.
--service-profile requires the isolated Linux service harness with a TLS fixture.
"""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import ssl
import subprocess
import tempfile
import threading
import time


FINAL_TEXT = "W7 loopback stream completed."


def run_launcher(command, root, env, timeout):
    windows = os.name == "nt"
    with subprocess.Popen(
        command, cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, encoding="utf-8", start_new_session=not windows,
        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if windows else 0,
    ) as process:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            # Stop the disposable process tree before dropping the launcher. Killing only the
            # launcher first can leave the native agent's captured output pipes open on Windows.
            if windows:
                if process.poll() is None:
                    taskkill = Path(env["SYSTEMROOT"]) / "System32" / "taskkill.exe"
                    subprocess.run([str(taskkill), "/PID", str(process.pid), "/T", "/F"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
            else:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
            raise
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def qualify(cli, claude, hold, mcp=False, service_profile=False, project_settings=False, backend=None):
    if backend and ({name for _, name in socket.if_nameindex()} != {"lo"} or os.getuid() == 0):
        raise RuntimeError("managed routes require unprivileged loopback isolation")
    model = "claude-haiku-4-5" if backend else "claude-sonnet-4-6"
    credential = "synthetic-w7-loopback-only"
    if service_profile:
        if {name for _, name in socket.if_nameindex()} != {"lo"}:
            raise RuntimeError("service probe requires a loopback-only network namespace")
        addresses = socket.getaddrinfo("api.anthropic.com", 443, type=socket.SOCK_STREAM)
        if {addr[0] for *_, addr in addresses} != {"127.0.0.1"}:
            raise RuntimeError("service probe requires a local TLS fixture for the pinned origin")
    retrieve_listed = False
    requests = []
    elapsed = []
    entered = time.monotonic()

    class Fixture(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def do_POST(self):
            nonlocal retrieve_listed
            size = int(self.headers["Content-Length"])
            if not 0 < size < 2**20:
                self.send_error(413, "Invalid loopback fixture request size")
                return
            request = json.loads(self.rfile.read(size))
            path = self.path.partition("?")[0]
            streaming = request.get("stream") is True
            requests.append((backend or path, streaming, round(time.monotonic() - entered, 3)))
            valid = path == "/v1/messages"
            if backend == "foundry":
                valid = (self.path == "/anthropic/v1/messages?beta=true"
                         and self.headers.get_all("x-api-key") == [credential]
                         and "authorization" not in self.headers)
            elif backend == "vertex":
                valid = (self.path == "/v1/projects/example-project/locations/us-east5/"
                         f"publishers/anthropic/models/{model}:streamRawPredict"
                         and self.headers.get_all("authorization") == ["Bearer " + credential]
                         and "x-api-key" not in self.headers)
            if not valid or not streaming or len(requests) != 1:
                # An assertion here closes the socket and can make Claude retry the fixture error.
                self.send_error(400, "Unexpected loopback request")
                return
            if mcp:
                retrieve_listed = any(
                    tool.get("name") == "mcp__tokenfold__tokenfold_retrieve"
                    and isinstance(tool.get("input_schema"), dict)
                    for tool in request.get("tools", [])
                )
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            def send(kind, **fields):
                json_data = json.dumps({"type": kind, **fields})
                encoded = f"event: {kind}\ndata: {json_data}\n\n".encode()
                self.wfile.write(f"{len(encoded):x}\r\n".encode() + encoded + b"\r\n")
                self.wfile.flush()

            def text(value):
                send("content_block_delta", index=0, delta={"type": "text_delta", "text": value})

            start = time.monotonic()
            send("message_start", message={
                "id": "msg_w7_loopback", "type": "message", "role": "assistant",
                "model": model if backend else request["model"], "content": [], "stop_reason": None,
                "stop_sequence": None, "usage": {"input_tokens": 20, "output_tokens": 0},
            })
            send("content_block_start", index=0, content_block={"type": "text", "text": ""})
            text("Stream opened. ")
            for checkpoint in range(20, hold, 20):
                time.sleep(max(0, start + checkpoint - time.monotonic()))
                send("ping")
                if checkpoint % 60 == 0:
                    text("Still streaming. ")
                    print(f"{checkpoint}s: loopback stream open", flush=True)
            time.sleep(max(0, start + hold - time.monotonic()))
            text(FINAL_TEXT)
            send("content_block_stop", index=0)
            send("message_delta", delta={"stop_reason": "end_turn", "stop_sequence": None},
                 usage={"output_tokens": 30})
            send("message_stop")
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            elapsed.append(time.monotonic() - start)

    with tempfile.TemporaryDirectory(prefix="tf-w7-loopback-") as temporary, \
            ThreadingHTTPServer(("127.0.0.1", 443 if service_profile else 0), Fixture) as server:
        if service_profile:
            tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            tls.minimum_version = ssl.TLSVersion.TLSv1_2
            tls.load_cert_chain("/tmp/fixture/localhost.crt", "/tmp/fixture/localhost.key")
            server.socket = tls.wrap_socket(server.socket, server_side=True)
        root = Path(temporary)
        home = root / "home"
        home.mkdir()
        for executable in (cli, cli.with_name("tokenfold-proxy" + cli.suffix)):
            shutil.copy2(executable, root / executable.name)
        env = {key: value for key, value in os.environ.items() if key.upper() in {
            "SYSTEMROOT", "WINDIR", "PATH", "PATHEXT", "COMSPEC", "TEMP", "TMP",
            "SYSTEMDRIVE", "PROGRAMFILES", "PROGRAMDATA",
        }}
        deny_external = "http://127.0.0.1:1"
        env.update(
            PATH=str(claude.parent) + os.pathsep + env.get("PATH", ""),
            HOME=str(home), USERPROFILE=str(home), APPDATA=str(home), LOCALAPPDATA=str(home),
            CLAUDE_CONFIG_DIR=str(home), CI="true", TOKENFOLD_CONFIG_DIR=str(home / "config"),
            TOKENFOLD_DATA_DIR=str(home / "data"), TOKENFOLD_PROXY_WORKERS="1",
            API_TIMEOUT_MS=str((hold + 98) * 1000), TOKENFOLD_ANALYTICS_ENABLED="false",
            DISABLE_TELEMETRY="1", DISABLE_ERROR_REPORTING="1", DISABLE_AUTOUPDATER="1",
            CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_PROMPT_CACHING="1",
            HTTP_PROXY=deny_external, HTTPS_PROXY=deny_external, ALL_PROXY=deny_external,
            NO_PROXY="127.0.0.1", NODE_USE_ENV_PROXY="1",
            ANTHROPIC_API_KEY=credential,
        )
        if service_profile:
            for key in ("TOKENFOLD_DATA_DIR", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME"):
                if not Path(os.environ[key]).is_absolute():
                    raise RuntimeError(f"service probe requires an absolute {key}")
                env[key] = os.environ[key]
            launch = ["launch", "claude", "--service-profile", "claude"]
        else:
            launch = (["launch", "claude", "--mcp", "--tool-search", "false"] if mcp
                      else ["launch", "claude", "--stateless"])
            if backend:
                del env["ANTHROPIC_API_KEY"]
                launch = ["launch", "claude-" + backend, "--model", model]
                if backend == "foundry":
                    env.update(ANTHROPIC_FOUNDRY_API_KEY=credential, ANTHROPIC_FOUNDRY_RESOURCE="example-resource")
                else:
                    env.update(ANTHROPIC_VERTEX_PROJECT_ID="example-project", CLOUD_ML_REGION="us-east5",
                               CLAUDE_CODE_SKIP_VERTEX_AUTH="1", ANTHROPIC_AUTH_TOKEN=credential)
            launch.extend(["--upstream", f"http://127.0.0.1:{server.server_port}"])
        if project_settings:
            launch.append("--project-settings")
            settings = root / ".claude/settings.local.json"
            settings.parent.mkdir()
            original = b'{ "env": { "KEEP": "yes" } }\r\n'
            settings.write_bytes(original)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            try:
                proc = run_launcher([
                    str(root / cli.name), *launch, "--", "-p", "--output-format", "json",
                    *([] if backend else ["--model", model]),
                    *([] if project_settings or backend else ["--setting-sources", ""]), "--strict-mcp-config",
                    "--no-session-persistence", "--tools", "", "--", "Return this simulated stream.",
                ], root, env, timeout=hold + 88)
            except subprocess.TimeoutExpired as error:
                raise RuntimeError(f"isolated Claude launch timed out: requests={requests!r} provider_finished={elapsed!r}") from error
            proof = f"requests={requests!r} provider_finished={elapsed!r}"
            if backend and credential in proc.stdout + proc.stderr:
                raise RuntimeError("managed credential leaked into launcher output")
            if proc.returncode:
                detail = "" if mcp else f"; {proc.stderr[-800:]}"
                raise RuntimeError(f"isolated Claude launch exited {proc.returncode}: {proof}{detail}")
            if project_settings:
                assert settings.read_bytes() == original, "Claude project settings were not restored"
            result = json.loads(proc.stdout)
            assert not result.get("is_error") and FINAL_TEXT in result["result"], proof
            assert len(requests) == 1 and len(elapsed) == 1 and elapsed[0] >= hold, proof
            if backend:
                print(f"PASS: Claude {backend} exact route and authentication")
            if service_profile:
                print("PASS: named Claude streamed through the managed service and local TLS fixture")
            if mcp:
                assert retrieve_listed, "missing launcher-provided Claude MCP retrieval tool"
                print("PASS: named Claude advertised Tokenfold MCP retrieval")
            print(
                f"PASS: one named-Claude loopback stream finished after {elapsed[0]:.3f}s "
                f"(default proxy timeout; explicit Claude API_TIMEOUT_MS={env['API_TIMEOUT_MS']})"
            )
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tokenfold", required=True, type=Path)
    parser.add_argument("--claude", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=602)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--service-profile", action="store_true", help="Join the isolated Claude user service")
    mode.add_argument("--mcp", action="store_true", help="Verify launch-time Tokenfold MCP registration")
    mode.add_argument("--project-settings", action="store_true", help="Verify temporary local settings routing")
    mode.add_argument("--backend", choices=["foundry", "vertex"])
    options = parser.parse_args()
    if not 1 <= options.seconds <= 602:
        parser.error("--seconds must be in 1..602")
    qualify(options.tokenfold.resolve(strict=True), options.claude.resolve(strict=True),
            options.seconds, options.mcp, options.service_profile, options.project_settings, options.backend)
