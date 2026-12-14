"""Check a stock Codex Responses turn against an isolated loopback fixture."""

import argparse
from contextlib import nullcontext
from datetime import datetime, timezone
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
from threading import Thread
from time import monotonic

from claude_compaction_loopback import provider_only


ANSWER = "tokenfold-offline-ok"
FIXTURE_KEY = "tokenfold-fixture-only"
PROMPTS = ["Reply to fixture first-note-37; use no tools.", "Reply to fixture resume-note-42; use no tools."]


def response_events(model, turn, answer=ANSWER, search=None, emit=False):
    text = {"type": "output_text", "text": answer, "annotations": []}
    item = {"id": f"msg_fixture_{turn}", "type": "message", "role": "assistant", "status": "completed", "content": [text]}
    if emit:
        item = {"type": "function_call", "name": "emit", "namespace": "mcp__fixture",
                "arguments": "{}", "call_id": "call_fixture_emit", "id": "fc_fixture_emit", "status": "completed"}
    elif search:
        item = {"type": "tool_search_call", "id": f"ts_fixture_{turn}", "call_id": search,
                "status": "completed", "execution": "client",
                "arguments": {"query": "tokenfold_retrieve", "limit": 5}}
    response = {
        "id": f"resp_fixture_{turn}", "object": "response", "created_at": 1, "model": model,
        "status": "completed", "output": [item], "usage": {
            "input_tokens": 10, "output_tokens": 5, "total_tokens": 15,
            "input_tokens_details": {"cached_tokens": 0}, "output_tokens_details": {"reasoning_tokens": 0},
        },
    }
    for event in (
        {"type": "response.created", "response": {**response, "output": [], "status": "in_progress"}},
        *([] if search or emit else [{"type": "response.output_item.added", "output_index": 0, "item": {**item, "content": []}},
        {"type": "response.output_text.delta", "item_id": item["id"], "output_index": 0, "content_index": 0, "delta": answer}]),
        {"type": "response.output_item.done", "output_index": 0, "item": item},
        {"type": "response.completed", "response": response},
    ):
        yield b"data: " + json.dumps(event).encode() + b"\n\n"


def run_interactive(command, cwd, env, answer, interrupt=False):
    from winpty import Backend, PtyProcess

    # This named Windows spike uses ConPTY, not an interactive desktop window.
    if interrupt:
        command = [sys.executable, str(Path(__file__).resolve()), "--check-console-cleanup", *command]
    process = PtyProcess.spawn(command, cwd=cwd, env=env, dimensions=(30, 120), backend=str(Backend.ConPTY))
    output = ""
    quitting = False
    submitted_exit = False
    deadline = monotonic() + 18
    try:
        while monotonic() < deadline:
            if not select.select([process.fileobj], [], [], 0.2)[0]:
                if not process.isalive():
                    break
                continue
            try:
                chunk = process.read(8192)
            except (EOFError, ConnectionResetError):
                break
            if "\x1b[6n" in chunk:
                process.write("\x1b[1;1R")
            output = (output + chunk)[-30000:]
            if answer and answer in output and not quitting:
                quitting = True
                if interrupt:
                    bound = re.search(r"tokenfold-proxy listening on (127\.0\.0\.1:\d+)", output)
                    assert bound, output[-2500:]
                    conn = HTTPConnection(bound[1], timeout=2)
                    try:
                        conn.request("GET", "/health")
                        status = json.load(conn.getresponse())
                        assert status["service"] == "tokenfold-proxy" and not status["registered"]
                    finally:
                        conn.close()
                    os.kill(status["pid"], signal.SIGTERM)
                    submitted_exit = True
                else:
                    process.write("/exit")
            elif quitting and not submitted_exit and "/exit" in output:
                process.write("\r")
                submitted_exit = True
        assert not process.isalive() and (answer is None or submitted_exit), (
            f"TUI did not complete and exit: {output[-2600:]!r}"
        )
        return subprocess.CompletedProcess(command, process.exitstatus, output, output)
    finally:
        process.close(force=True)


def assert_exec_http_fallback(stderr, endpoint, path="/v1/responses"):
    # An early refusal need not reach the proxy worker's access log.
    websocket = f"ws://{endpoint.removeprefix('http://')}{path}"
    expected = f"failed to connect to websocket: HTTP error: 426 Upgrade Required, url: {websocket}"
    assert any(line.rstrip().endswith(expected) for line in stderr.splitlines()), (
        f"Codex did not observe a local 426 at {websocket}: {stderr[-2500:]}"
    )


def probe_chatgpt(codex, tokenfold):
    path = "/backend-api/codex/responses"
    requests = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            requests.append("unexpected_get")
            self.send_error(404)

        def do_POST(self):
            requests.append(self.path)
            size = int(self.headers.get("Content-Length", "0"))
            if (self.path != path or not 0 < size <= 1024 * 1024
                    or self.headers.get_all("Authorization") != [f"Bearer {FIXTURE_KEY}"]
                    or self.headers.get_all("ChatGPT-Account-Id") != ["fixture-account"]
                    or self.headers.get_content_type() != "application/json"
                    or "Content-Encoding" in self.headers):
                self.send_error(400)
                return
            body = json.loads(self.rfile.read(size))
            if body.get("model") != "gpt-5.4" or not body.get("input") or body.get("stream") is not True:
                self.send_error(400)
                return
            data = b"".join(response_events(body["model"], 1))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with (tempfile.TemporaryDirectory(prefix="tokenfold-account-") as temp,
          ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server):
        env = {"HOME": temp, "CODEX_HOME": temp, "PATH": os.defpath}
        root = Path(temp)
        (root / "config.toml").write_text(
            'web_search = "disabled"\ncheck_for_update_on_startup = false\n'
            '[analytics]\nenabled = false\n[features]\napps = false\nenable_request_compression = false\n',
            encoding="utf8",
        )
        # Keep the synthetic login fresh so a later CI run never needs token refresh.
        auth = json.dumps({
            "auth_mode": "chatgpt",
            "tokens": {"id_token": "fixture.e30.fixture", "access_token": FIXTURE_KEY,
                       "refresh_token": "not-a-credential", "account_id": "fixture-account"},
            "last_refresh": datetime.now(timezone.utc).isoformat(),
        }).encode()
        (root / "auth.json").write_bytes(auth)
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with provider_only(tokenfold, temp, env, f"http://127.0.0.1:{server.server_port}",
                               extra_args=("--no-env-proxy", "--upstream-provider", "codex-chatgpt")) as endpoint:
                result = subprocess.run([
                    str(codex), "exec", "-c", f'openai_base_url="{endpoint}/backend-api/codex"',
                    "-c", f'chatgpt_base_url="{endpoint}/backend-api/"', "--model", "gpt-5.4",
                    "--skip-git-repo-check", "--sandbox", "read-only", "--json", "--ephemeral", PROMPTS[0],
                ], cwd=temp, env=env, stdin=subprocess.DEVNULL, timeout=40, capture_output=True, text=True)
                assert_exec_http_fallback(result.stderr, endpoint, path)
                assert result.returncode == 0 and ANSWER in result.stdout, result.stderr[-2500:]
                assert '"type":"turn.completed"' in result.stdout, result.stdout[-2500:]
        finally:
            server.shutdown()
            worker.join()
        assert requests == [path], requests
        assert (root / "auth.json").read_bytes() == auth, "Codex modified the synthetic credential"
    print(json.dumps({"provider": "codex-chatgpt", "synthetic": True, "http_fallback": True, "completed": True}))


def offers_retrieve(tools):
    for tool in tools:
        if tool.get("type") == "function" and tool.get("name") in {
            "mcp__tokenfold__tokenfold_retrieve", "tokenfold_retrieve",
        }:
            return True
        if (tool.get("type") == "namespace" and tool.get("name") in {"mcp__tokenfold", "tokenfold"}
                and any(item.get("name") == "tokenfold_retrieve" for item in tool.get("tools", []))):
            return True
    return False


def check_resume_prefix(first, resumed):
    original = json.loads(first)
    current = json.loads(resumed)
    # Locate the actual first input array, then compare bytes, not reserialized objects.
    history = b'"input":' + json.dumps(original["input"], ensure_ascii=False, separators=(",", ":")).encode()
    assert original["input"] and first.count(history) == 1, "cannot locate the original Codex history"
    prefix = first[:first.index(history) + len(history) - 1]
    assert resumed.startswith(prefix + b","), "Codex changed the pre-resume wire prefix"
    assert original["prompt_cache_key"] and original["prompt_cache_key"] == current["prompt_cache_key"], "cache key drift"
    assert original["tools"] == current["tools"], "tool catalog drift"


def probe(codex, tokenfold, launcher=False, interactive=False, mcp=False):
    launch_args = [str(tokenfold), "launch", "codex", *(["--mcp"] if mcp else [])]
    prompts = ["review", PROMPTS[1]] if launcher else PROMPTS
    events = []
    received_prompts = []
    launcher_requests = []
    exercise_tool = launcher and not interactive and not mcp
    retrieve_offers = []
    searches = set()
    thread_ids = []

    class Fixture(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_):
            pass

        def reply(self, code, body=b"", kind="application/json"):
            self.send_response(code)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def do_CONNECT(self):
            events.append("denied_connect")
            self.reply(403)

        def do_GET(self):
            if self.path == "/v1/responses" and self.headers.get("Upgrade", "").lower() == "websocket":
                events.append("websocket")
                self.reply(426)
            else:
                events.append("models" if self.path.split("?", 1)[0] == "/v1/models" else "unexpected_get")
                self.reply(404)

        def do_POST(self):
            if self.path != "/v1/responses" or self.headers.get("Authorization") != f"Bearer {FIXTURE_KEY}":
                events.append("denied_post")
                self.reply(403)
                return
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 1024 * 1024:
                self.reply(400)
                return
            raw = self.rfile.read(size)
            body = json.loads(raw)
            if launcher and not interactive:
                launcher_requests.append(raw)
            texts = (part.get("text") for item in body["input"] if item.get("role") == "user"
                     for part in item.get("content", []) if part.get("type") == "input_text")
            received_prompts.append(tuple(prompts.index(text) for text in texts if text in prompts))
            events.append("responses")
            newest = max(received_prompts[-1], default=-1)
            answer = f"{ANSWER}-{newest}" if interactive else ANSWER
            # Codex may defer MCP tools. Request a fresh lookup on each turn so a
            # resumed session cannot pass by replaying the first turn's catalog.
            search_id = f"call_fixture_search_{newest}"
            tools = body.get("tools", [])
            offered = offers_retrieve(tools) or any(
                item.get("type") == "tool_search_output" and item.get("call_id") == search_id
                and offers_retrieve(item.get("tools", [])) for item in body["input"]
            )
            retrieve_offers.append(offered)
            search = None
            if (mcp and not offered and newest not in searches
                    and any(tool.get("type") == "tool_search" for tool in tools)):
                searches.add(newest)
                search = search_id
            stream = response_events(body["model"], len(received_prompts), answer, search,
                                     emit=exercise_tool and len(received_prompts) == 1)
            self.reply(200, b"".join(stream), "text/event-stream")

    with (tempfile.TemporaryDirectory(prefix="tokenfold-codex-") as temp,
          ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server):
        base = f"http://127.0.0.1:{server.server_port}"
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            (Path(temp) / "codex").mkdir()
            env = {k: v for k, v in os.environ.items() if k.upper() in {"SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "TMP", "TEMP"}}
            env.update({
                "PATH": str(codex.parent) + os.pathsep + os.defpath,
                "HOME": temp, "USERPROFILE": temp, "APPDATA": temp, "LOCALAPPDATA": temp,
                "CODEX_HOME": str(Path(temp) / "codex"), "TOKENFOLD_DATA_DIR": str(Path(temp) / "tokenfold"),
                "HTTP_PROXY": base, "HTTPS_PROXY": base, "ALL_PROXY": base, "NO_PROXY": "127.0.0.1,localhost",
                "CODEX_API_KEY": FIXTURE_KEY,
                "TOKENFOLD_PROXY_NO_ENV_PROXY": "true", "TOKENFOLD_ANALYTICS_ENABLED": "false",
            })
            # Use a conflicting, local-only config to check the managed route wins.
            config_path = Path(temp) / "codex/config.toml"
            config_path.write_text(
                f'model_provider = "unused_fixture"\nopenai_base_url = "{base}/must-not-use"\n'
                'web_search = "disabled"\ncheck_for_update_on_startup = false\n'
                '[analytics]\nenabled = false\n[features]\napps = false\n'
                '[model_providers.unused_fixture]\n'
                f'name = "Unused fixture"\nbase_url = "{base}/must-not-use"\nwire_api = "responses"\n',
                encoding="utf8",
            )
            if exercise_tool:
                with config_path.open("a", encoding="utf8") as config:
                    print("[mcp_servers.fixture]", file=config)
                    print("command =", json.dumps(sys.executable), file=config)
                    print("args =", json.dumps(["-B", str(Path(__file__).resolve()), "--mcp-fixture"]), file=config)
            auth_path = Path(temp) / "codex/auth.json"
            auth_before = json.dumps({
                "auth_mode": "apikey",
                "OPENAI_API_KEY": FIXTURE_KEY if interactive else "unused-stored-fixture",
            }).encode() + b"\n"
            if interactive:
                # The stock TUI does not read CODEX_API_KEY; use a native saved API key.
                if not launcher:
                    env.pop("CODEX_API_KEY")
                env["TERM"] = "xterm-256color"
                with config_path.open("a", encoding="utf8") as config:
                    config.write(f'\n[projects.{json.dumps(temp)}]\ntrust_level = "trusted"\n')
                    # Seed the release notice the native UI otherwise records on first display.
                    config.write('\n[tui.model_availability_nux]\n"gpt-5.6-sol" = 10\n')
            if interactive and launcher:
                refused = run_interactive(
                    [*launch_args, "--upstream", base, "--", "--no-alt-screen"],
                    temp, env, None,
                )
                assert refused.returncode == 2 and "native saved API-key login" in refused.stdout, refused.stdout
                assert "tokenfold-proxy listening" not in refused.stdout and not events
            auth_path.write_bytes(auth_before)
            config_before = config_path.read_bytes()
            common = [
                "--skip-git-repo-check", "--json", "--model", "gpt-5.4", "--sandbox", "read-only",
            ]
            for i, prompt in enumerate(prompts):
                before_events, before_prompts = len(events), len(received_prompts)
                if interactive:
                    forwarded = [*(["resume", "--last"] if i else []),
                                 "--no-alt-screen", "--model", "gpt-5.6-terra", "--sandbox", "read-only",
                                 *([] if i else ["--"]), prompt]
                else:
                    forwarded = ["e" if i else "exec", *common, *(["resume", "--last"] if i else []),
                                 *(["--"] if launcher and not i else []), prompt]
                with tempfile.TemporaryFile(mode="w+", encoding="utf8") as proxy_log:
                    ingress = provider_only(tokenfold, temp, env, base, stderr=proxy_log) if tokenfold and not launcher else nullcontext(base)
                    with ingress as endpoint:
                        if launcher:
                            command = [*launch_args, "--upstream", base, "--", *forwarded]
                        elif tokenfold:
                            preview = subprocess.check_output([
                                str(tokenfold), "launch", "codex", "--dry-run", "--stateless", "--upstream", base,
                                "--", *forwarded,
                            ], cwd=temp, env={**env, "TOKENFOLD_PORT": endpoint.rsplit(":", 1)[1]}, text=True, timeout=5)
                            route = json.loads(preview)["argv"]
                            if interactive:
                                command = [str(codex), *route, *forwarded]
                            else:
                                assert route[0] == forwarded[0], route
                                command = [str(codex), *route, *forwarded[1:]]
                        else:
                            route = [forwarded[0], "-c", 'model_provider="openai"', "-c", f'openai_base_url="{endpoint}/v1"']
                            command = [str(codex), *route, *forwarded[1:]]
                        try:
                            if interactive:
                                result = run_interactive(command, temp, env, f"{ANSWER}-{i}")
                            else:
                                result = subprocess.run(command, cwd=temp, env=env,
                                                        stdin=subprocess.DEVNULL, timeout=25, capture_output=True,
                                                        text=True, encoding="utf8")
                        except subprocess.TimeoutExpired as error:
                            raise AssertionError(f"Codex probe timed out: {events}, {error.stdout!r}, {error.stderr!r}") from None
                    if launcher:
                        bound = re.search(r"tokenfold-proxy listening on 127\.0\.0\.1:(\d+)", result.stderr)
                        assert bound, result.stderr
                        if interactive:
                            assert "GET /v1/responses -> 426 " in result.stderr, result.stderr
                        else:
                            assert_exec_http_fallback(result.stderr, f"http://127.0.0.1:{bound[1]}")
                        with socket.socket() as check:
                            check.settimeout(1)
                            assert check.connect_ex(("127.0.0.1", int(bound[1]))) != 0, "owned proxy outlived launcher"
                        assert not (Path(temp) / "tokenfold/run").exists(), "stateless launcher wrote a run registry"
                    elif tokenfold:
                        if interactive:
                            proxy_log.seek(0)
                            assert any(line.startswith("GET /v1/responses -> 426 ") for line in proxy_log), "Codex did not negotiate a local 426"
                        else:
                            assert_exec_http_fallback(result.stderr, endpoint)
                assert result.returncode == 0, f"exit {result.returncode}: {result.stdout[-2500:]}\n{result.stderr[-2500:]}\n{events}"
                assert ANSWER in result.stdout, result.stdout[-2500:]
                assert tuple(range(i + 1)) in received_prompts[before_prompts:], received_prompts
                if launcher:
                    if i and not interactive:
                        if exercise_tool:
                            from claude_compaction_loopback import fixture_rows
                            assert before_prompts == 2, "expected one tool round trip"
                            followup = launcher_requests[1]
                            output = json.loads(followup)["input"][-1]
                            assert output["call_id"] == "call_fixture_emit"
                            parts = json.loads(output["output"].split("\nOutput:\n", 1)[1])
                            assert parts[0]["text"] == json.dumps(fixture_rows(TOOL_ROWS), separators=(",", ":"))
                            check_resume_prefix(followup, launcher_requests[before_prompts])
                        # Also compare before any deferred tool lookup.
                        check_resume_prefix(launcher_requests[0], launcher_requests[before_prompts])
                    assert any(retrieve_offers[before_prompts:]) == mcp, (
                        f"unexpected Tokenfold retrieval tool availability on turn {i + 1} (mcp={mcp})"
                    )
                transport = [event for event in events[before_events:] if event in {"websocket", "responses"}]
                assert transport and transport[0] == ("responses" if tokenfold else "websocket"), transport
                assert transport[-1] == "responses", transport
                if interactive:
                    (rollout,) = (Path(temp) / "codex/sessions").rglob("rollout-*.jsonl")
                    with rollout.open(encoding="utf8") as stream:
                        thread_ids.append(json.loads(stream.readline())["payload"]["id"])
                else:
                    assert '"type":"turn.completed"' in result.stdout, result.stdout[-2500:]
                    rows = [json.loads(line) for line in result.stdout.splitlines()]
                    thread_ids.append(next(row["thread_id"] for row in rows if row["type"] == "thread.started"))
            for rollout in (Path(temp) / "codex/sessions").rglob("rollout-*.jsonl"):
                with rollout.open(encoding="utf8") as stream:
                    record = json.loads(stream.readline())
                if record.get("type") == "session_meta" and record["payload"].get("id") == thread_ids[0]:
                    assert record["payload"]["model_provider"] == "openai", "the session changed provider identity"
                    break
            else:
                raise AssertionError("the native Codex session was not recorded")
            assert auth_path.read_bytes() == auth_before, "Codex modified the saved credential"
            assert config_path.read_bytes() == config_before, "Codex modified the scratch configuration"
            if interactive and launcher:
                command = [
                    *launch_args, "--upstream", base, "--",
                    "--no-alt-screen", "--model", "gpt-5.6-terra", "--sandbox", "read-only", "--", prompts[0],
                ]
                interrupted = run_interactive(command, temp, env, f"{ANSWER}-0", interrupt=True)
                assert "owned proxy exited while the agent was running" in interrupted.stdout, interrupted.stdout[-2500:]
                assert interrupted.returncode != 0 and "tokenfold-fixture-console-restored=True" in interrupted.stdout, (
                    interrupted.stdout[-2500:]
                )
                before_events = len(events)
                wrong_key = auth_before.replace(FIXTURE_KEY.encode(), b"other-saved-fixture-key")
                auth_path.write_bytes(wrong_key)
                mismatched = run_interactive(command, temp, env, "POST /v1/responses -> 401 ")
                assert mismatched.returncode == 0 and len(events) == before_events
                assert auth_path.read_bytes() == wrong_key
        finally:
            server.shutdown()
            worker.join()
    assert len(thread_ids) == 2 and thread_ids[0] == thread_ids[1], "did not resume the original thread"
    transport = [event for event in events if event in {"websocket", "responses"}]
    assert transport and transport[-1] == "responses", transport
    assert "denied_post" not in events, events
    if tokenfold:
        assert "websocket" not in transport, transport
    else:
        assert transport[0] == "websocket", transport
    print(json.dumps({"provider": "openai", "proxy": bool(tokenfold), "launcher": launcher, "interactive": interactive, "upstream": transport,
                      **({"mcp_retrieve_offered": True} if mcp else {}),
                      **({"resume_prefix_verified": True} if launcher and not interactive else {}),
                      "blocked_other_connects": events.count("denied_connect"), "resumed": True, "completed": True}))


# Stay below the stock Codex tool truncation limit.
TOOL_ROWS = 36

if __name__ == "__main__":
    if sys.argv[1:] == ["--mcp-fixture"]:
        from claude_compaction_loopback import mcp_fixture
        mcp_fixture(TOOL_ROWS)
        sys.exit(0)
    if sys.argv[1:2] == ["--check-console-cleanup"]:
        # Keep the same pseudoconsole alive long enough to observe after Tokenfold exits.
        from ctypes import WinDLL, WinError, byref
        from ctypes.wintypes import BOOL, DWORD, HANDLE, LPDWORD

        kernel = WinDLL("kernel32", use_last_error=True)
        kernel.GetStdHandle.argtypes, kernel.GetStdHandle.restype = (DWORD,), HANDLE
        kernel.GetConsoleMode.argtypes, kernel.GetConsoleMode.restype = (HANDLE, LPDWORD), BOOL

        def modes():
            result = []
            for number in (-10, -11):
                mode = DWORD()
                if not kernel.GetConsoleMode(kernel.GetStdHandle(number), byref(mode)):
                    raise WinError()
                result.append(mode.value)
            return result

        original = modes()
        completed = subprocess.run(sys.argv[2:])
        print(f"tokenfold-fixture-console-restored={modes() == original}", flush=True)
        sys.exit(completed.returncode)

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--tokenfold", type=Path, help="Use the tokenfold-proxy binary beside this CLI")
    parser.add_argument("--launcher", action="store_true", help="Run the real Tokenfold launcher rather than its preview")
    parser.add_argument("--mcp", action="store_true", help="Require the launcher's Tokenfold retrieval tool on both turns")
    parser.add_argument("--interactive", action="store_true", help="Use the stock TUI with the preview (Windows; requires pywinpty)")
    parser.add_argument("--codex-chatgpt", action="store_true", help="Probe only the synthetic ChatGPT account route")
    args = parser.parse_args()
    if args.mcp and not args.launcher:
        parser.error("--mcp requires --launcher")
    if not args.codex:
        parser.error("Codex executable not found")
    if args.launcher and not args.tokenfold:
        parser.error("--launcher requires --tokenfold")
    if args.interactive and (os.name != "nt" or not args.tokenfold):
        parser.error("--interactive requires Windows and --tokenfold")
    if args.codex_chatgpt:
        if not args.tokenfold or args.launcher or args.interactive:
            parser.error("--codex-chatgpt requires --tokenfold without --launcher or --interactive")
        if (sys.platform != "linux" or os.getuid() == 0
                or {name for _, name in socket.if_nameindex()} != {"lo"}):
            parser.error("--codex-chatgpt requires a non-root isolated Linux loopback namespace")
    codex = args.codex.resolve()
    print(subprocess.check_output([str(codex), "--version"], text=True).strip(), flush=True)
    if args.codex_chatgpt:
        probe_chatgpt(codex, args.tokenfold.resolve())
    else:
        probe(codex, args.tokenfold.resolve() if args.tokenfold else None, args.launcher, args.interactive, args.mcp)
