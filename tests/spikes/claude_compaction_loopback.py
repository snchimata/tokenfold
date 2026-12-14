"""Replay the P56 native-Claude compaction fixture with a synthetic loopback provider."""
import argparse
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from queue import Queue, Empty
import signal
import subprocess
import sys
import tempfile
from threading import Thread
import time


TOOL = "mcp__fixture__emit"
FIXTURE = Path(__file__).resolve().parents[1] / "fixtures" / "agent-replay" / "claude-compaction.json"
WINDOWS = os.name == "nt"


def fixture_rows(count=120):
    return [{"name": f"fixture-{i:04}", "status": "complete", "check": "fixture constant", "value": i} for i in range(count)]


def mcp_fixture(count=120):
    for line in sys.stdin:
        msg = json.loads(line)
        if "id" not in msg:
            continue
        method = msg["method"]
        if method == "initialize":
            result = {
                "protocolVersion": msg["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fixture", "version": "1"},
            }
        elif method == "tools/list":
            result = {"tools": [{
                "name": "emit", "annotations": {"readOnlyHint": True, "destructiveHint": False, "openWorldHint": False},
                "description": "Emit deterministic synthetic data",
                "inputSchema": {"type": "object", "properties": {}},
            }]}
        elif method == "tools/call" and msg["params"]["name"] == "emit":
            result = {"content": [{"type": "text", "text": json.dumps(fixture_rows(count), indent=10)}]}
        else:
            result = {}
        print(json.dumps({"jsonrpc": "2.0", "id": msg["id"], "result": result}), flush=True)


@contextmanager
def provider_only(tokenfold, root, env, upstream, stderr=subprocess.DEVNULL, *, extra_args=()):
    proxy_bin = tokenfold.with_name("tokenfold-proxy" + tokenfold.suffix)
    with subprocess.Popen([
        str(proxy_bin), "--launch-stdio", "--stateless", "--bind", "127.0.0.1:0",
        "--upstream", upstream, "--insecure-upstream", "--client-usage", "provider", *extra_args,
    ], cwd=root, env=env, text=True, encoding="utf-8", stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=stderr,
    ) as process:
        ready = Queue()
        Thread(target=lambda: ready.put(process.stdout.readline()), daemon=True).start()
        try:
            bound = json.loads(ready.get(timeout=10))["bind"]
            assert bound.startswith("127.0.0.1:"), bound
            yield f"http://{bound}"
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


def stop_tree(child):
    try:
        if WINDOWS:
            subprocess.run(
                [str(Path(os.environ["SYSTEMROOT"]) / "System32" / "taskkill.exe"),
                 "/PID", str(child.pid), "/T", "/F"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
            )
        else:
            os.killpg(child.pid, signal.SIGKILL)
    except (OSError, subprocess.TimeoutExpired):
        pass
    finally:
        if child.poll() is None:
            child.kill()
    child.wait(timeout=5)


def run(claude, tokenfold, fixture, mode, reference=None):
    exchanges = set()
    tool_requests = []
    compact_at = []
    turn = 0
    serial = 0

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def handle(self):
            try:
                super().handle()
            except (BrokenPipeError, ConnectionResetError):
                pass

        def do_POST(self):
            nonlocal serial
            wire = self.rfile.read(int(self.headers["Content-Length"]))
            request = json.loads(wire)
            if "count_tokens" in self.path:
                body = b'{"input_tokens":300}'
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(body)))
                self.send_header("connection", "close")
                self.end_headers()
                self.wfile.write(body)
                return
            messages = request.get("messages", [])
            serial += 1
            tool_call = len(messages) == 1 and TOOL in {
                tool.get("name") for tool in request.get("tools", [])
            }
            content = messages[-1]["content"]
            tool_result = turn == 0 and isinstance(content, list) and any(
                block.get("type") == "tool_result" for block in content
            )
            reported = fixture["original_input"] if tool_result else 100
            if tool_result:
                if reference is not None:
                    # The fake provider models the byte-estimator savings, not a live tokenizer.
                    reported -= (reference + 3) // 4 - (len(wire) + 3) // 4
                exchanges.add((len(wire), reported))
            if tool_result or turn:
                tool_requests.append((turn, wire))
            usage = {
                "input_tokens": reported,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "output_tokens": 5,
            }
            answer = {
                "type": "message", "id": f"msg_fixture{serial}", "role": "assistant",
                "model": request["model"], "content": [{"type": "text", "text": "Fixture response."}],
                "stop_reason": "tool_use" if tool_call else "end_turn", "stop_sequence": None, "usage": usage,
            }
            if request.get("stream"):
                own_message = {**answer, "content": [], "stop_reason": None}
                events = [
                    ("message_start", {"message": own_message}),
                    ("content_block_start", {"index": 0, "content_block":
                        {"type": "tool_use", "id": "toolu_p56_fixture", "name": TOOL, "input": {}}
                        if tool_call else {"type": "text", "text": ""}}),
                    ("content_block_delta", {"index": 0, "delta":
                        {"type": "input_json_delta", "partial_json": "{}"}
                        if tool_call else {"type": "text_delta", "text": "Fixture response."}}),
                    ("content_block_stop", {"index": 0}),
                    ("message_delta", {"delta": {"stop_reason": answer["stop_reason"], "stop_sequence": None}, "usage": usage}),
                    ("message_stop", {}),
                ]
                body = "".join(
                    f"event: {kind}\ndata: {json.dumps({'type': kind, **value})}\n\n"
                    for kind, value in events
                ).encode()
                mime = "text/event-stream"
            else:
                body = json.dumps(answer).encode()
                mime = "application/json"
            self.send_response(200)
            self.send_header("content-type", mime)
            self.send_header("content-length", str(len(body)))
            self.send_header("connection", "close")
            self.end_headers()
            self.wfile.write(body)

    with tempfile.TemporaryDirectory(prefix="tf-p56-") as temp, ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        root = Path(temp)
        home = root / "home"
        home.mkdir()
        base = f"http://127.0.0.1:{server.server_port}"
        env = {k: v for k, v in os.environ.items() if k.upper() in {
            "SYSTEMROOT", "WINDIR", "PATH", "PATHEXT", "COMSPEC", "TEMP", "TMP",
            "SYSTEMDRIVE", "PROGRAMFILES", "PROGRAMDATA",
        }}
        deny = "http://127.0.0.1:1"
        env.update(
            HOME=str(home), USERPROFILE=str(home), APPDATA=str(home), LOCALAPPDATA=str(home),
            CLAUDE_CONFIG_DIR=str(home), CI="true", ANTHROPIC_API_KEY="synthetic-p56-local-only",
            ANTHROPIC_BASE_URL=base, CLAUDE_CODE_AUTO_COMPACT_WINDOW=str(fixture["window"]),
            DISABLE_TELEMETRY="1", DISABLE_ERROR_REPORTING="1", DISABLE_AUTOUPDATER="1",
            CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1", DISABLE_PROMPT_CACHING="1",
            HTTP_PROXY=deny, HTTPS_PROXY=deny, ALL_PROXY=deny, NO_PROXY="127.0.0.1",
            NODE_USE_ENV_PROXY="1", API_TIMEOUT_MS="8000",
            TOKENFOLD_PROXY_WORKERS="1", TOKENFOLD_CONFIG_DIR=str(home / "tf-config"),
            TOKENFOLD_DATA_DIR=str(home / "tf-data"), TOKENFOLD_POLICY_DEADLINE_MS="1000",
        )
        env["PATH"] = str(claude.parent) + os.pathsep + env.get("PATH", "")
        cmd = [str(claude)]
        if mode == "uncompressed":
            cmd = [str(tokenfold), "launch", "claude", "--stateless", "--upstream", base, "--"]
        cmd += [
            "-p", "--input-format", "stream-json", "--output-format",
            "stream-json", "--verbose", "--model", fixture["model"], "--tools", "",
            "--setting-sources", "", "--strict-mcp-config", "--no-session-persistence",
        ]
        config = root / "mcp.json"
        config.write_text(json.dumps({"mcpServers": {"fixture": {
            "command": sys.executable, "args": [str(Path(__file__).resolve()), "--mcp-fixture"],
        }}}), encoding="utf-8")
        cmd += ["--mcp-config", str(config), "--allowedTools", TOOL]
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            with ExitStack() as stack:
                if mode == "provider":
                    env["ANTHROPIC_BASE_URL"] = stack.enter_context(provider_only(tokenfold, root, env, base))
                child = stack.enter_context(subprocess.Popen(
                    cmd, cwd=root, env=env, text=True, encoding="utf-8", stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                    start_new_session=not WINDOWS,
                    creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if WINDOWS else 0,
                ))
                events = Queue()
                def receive():
                    try:
                        for line in child.stdout:
                            events.put(json.loads(line))
                    finally:
                        events.put(None)
                Thread(target=receive, daemon=True).start()
                try:
                    for turn in range(4):
                        print(json.dumps({"type": "user", "message": {
                            "role": "user", "content": f"Answer the isolated fixture turn {turn}."
                        }}), file=child.stdin, flush=True)
                        deadline = time.monotonic() + 15
                        while True:
                            event = events.get(timeout=max(0.1, deadline - time.monotonic()))
                            assert event is not None, "native stream closed"
                            if event.get("type") == "system" and event.get("subtype") == "compact_boundary":
                                metadata = event["compact_metadata"]
                                assert metadata["trigger"] == "auto", mode
                                compact_at.append({"pre_tokens": metadata["pre_tokens"], "user_turn": turn + 1})
                            if event.get("type") == "result":
                                assert not event.get("is_error"), "native turn failed"
                                break
                    child.stdin.close()
                    assert child.wait(timeout=5) == 0
                except Empty as exc:
                    raise RuntimeError("native turn timed out") from exc
                finally:
                    if child.poll() is None:
                        stop_tree(child)
        finally:
            server.shutdown()
            worker.join()
        if WINDOWS:
            time.sleep(.4)
    assert len(exchanges) == 1, (mode, exchanges)
    first = tool_requests[0][1]
    history = json.loads(first)["messages"]
    block, = (part for part in history[-1]["content"] if part.get("type") == "tool_result")
    text, = block["content"]
    assert json.loads(text["text"]) == fixture_rows()
    if not compact_at:
        # Pin through the tool result, not the moving cache boundary on later prompts.
        prefix = b'"messages":' + json.dumps(history, ensure_ascii=False, separators=(",", ":")).encode()[:-1]
        assert prefix + b"]" in first
        assert [index for index, _ in tool_requests] == [0, 1, 2, 3]
        for index, wire in tool_requests[1:]:
            assert prefix + b"," in wire, (mode, index, "tool prefix changed")
    size, reported = exchanges.pop()
    return {"request_bytes": size, "provider_input": reported, "compactions": compact_at}


if __name__ == "__main__":
    if sys.argv[1:] == ["--mcp-fixture"]:
        mcp_fixture()
        sys.exit(0)
    parser = argparse.ArgumentParser()
    parser.add_argument("--claude", type=Path, required=True)
    parser.add_argument("--tokenfold", type=Path, required=True)
    args = parser.parse_args()
    claude = args.claude.absolute()
    expected_name = "claude.exe" if WINDOWS else "claude"
    actual_name = claude.name.casefold() if WINDOWS else claude.name
    if not claude.is_file() or actual_name != expected_name:
        parser.error(f"--claude must point to the native {expected_name} executable")
    tokenfold = args.tokenfold.resolve(strict=True)
    fixture = json.loads(FIXTURE.read_text(encoding="utf-8"))
    version = subprocess.check_output([str(claude), "--version"], text=True, timeout=10).split()[0]
    assert version == fixture["claude_code_version"], f"fixture requires Claude Code {fixture['claude_code_version']}"
    for at_boundary in (False, True):
        case = {**fixture, "original_input": fixture["boundary_input"] - int(not at_boundary)}
        direct = run(claude, tokenfold, case, "direct")
        projected = run(claude, tokenfold, case, "uncompressed", direct["request_bytes"])
        evidence = {"original_input": case["original_input"], "direct": direct, "uncompressed": projected}
        assert projected["request_bytes"] < direct["request_bytes"]
        assert projected["provider_input"] < direct["provider_input"]
        assert projected["compactions"] == direct["compactions"]
        assert len(direct["compactions"]) == int(at_boundary), evidence
        if at_boundary:
            provider = run(claude, tokenfold, case, "provider", direct["request_bytes"])
            evidence["provider"] = provider
            assert projected["request_bytes"] == provider["request_bytes"]
            assert projected["provider_input"] == provider["provider_input"]
            assert not provider["compactions"], evidence
        print(json.dumps(evidence), flush=True)
