"""Run both OpenCode 1.19.6 launcher routes in a Linux loopback-only namespace."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import socket
from tempfile import TemporaryDirectory
from threading import Thread

from claude_stream_loopback import run_launcher


KEY = "synthetic-opencode-loopback-only"
MODEL = "gpt-4o-mini"
ANSWER = "tokenfold-a13-stream-ok"
PROMPT = "Reply to fixture note 736. Do not use tools."


def qualify(cli, opencode, standalone):
    requests = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= 2**20:
                self.send_error(413)
                return
            body = json.loads(self.rfile.read(size))
            requests.append((self.path, body.get("model"), body.get("stream"),
                             self.headers.get("Authorization") == f"Bearer {KEY}",
                             PROMPT in json.dumps(body.get("messages"))))
            if requests[-1] != ("/v1/chat/completions", MODEL, True, True, True):
                self.send_error(400)
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            for delta in ({"role": "assistant"}, {"content": ANSWER}, {}):
                chunk = {
                    "id": "chatcmpl-test", "object": "chat.completion.chunk",
                    "model": MODEL, "created": 1700000000,
                    "choices": [{"index": 0, "delta": delta, "finish_reason": None if delta else "stop"}],
                }
                self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
            self.wfile.write(b"data: [DONE]\n\n")

    with TemporaryDirectory(prefix="tf-opencode-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        root = Path(tmp)
        home = root / "home"
        home.mkdir()
        project = root / "project"
        project.mkdir()
        config = project / ".opencode/tokenfold.json"
        original = b'{ "autoupdate": false }\r\n'
        if standalone:
            config.parent.mkdir()
            config.write_bytes(original)
        env = dict(
            HOME=str(home), PATH=f"{opencode.parent}:/usr/bin:/bin", CI="true",
            TOKENFOLD_DATA_DIR=str(home / "data"), TOKENFOLD_CONFIG_DIR=str(home / "config"),
            TOKENFOLD_ANALYTICS_ENABLED="false", TOKENFOLD_PROXY_WORKERS="1",
            OPENAI_API_KEY=KEY, OPENCODE_DISABLE_AUTOUPDATE="1",
            OPENCODE_DISABLE_MODELS_FETCH="1", OPENCODE_DISABLE_DEFAULT_PLUGINS="1",
            NO_PROXY="127.0.0.1", HTTPS_PROXY="http://127.0.0.1:1", HTTP_PROXY="http://127.0.0.1:1",
        )
        version = run_launcher([str(opencode), "--version"], project, env, timeout=15)
        assert version.returncode == 0 and version.stdout.strip() == "1.19.6", version.stdout
        launch = [str(cli), "launch", "opencode", "--stateless",
                  "--upstream", f"http://127.0.0.1:{server.server_port}"]
        if standalone:
            launch.append("--standalone")
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            proc = run_launcher(
                [*launch, "--", "run", "--format", "json", "--title", "A13", PROMPT],
                project, env, timeout=60,
            )
        finally:
            server.shutdown()
            thread.join()
        assert config.read_bytes() == original if standalone else not config.exists()
        if proc.returncode or requests != [("/v1/chat/completions", MODEL, True, True, True)]:
            raise RuntimeError(f"exit={proc.returncode} requests={requests!r} {proc.stderr[-600:]} {proc.stdout[-600:]}")
        events = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
        assert any(event.get("type") == "text" and event["part"]["text"] == ANSWER
                   for event in events), proc.stdout[-600:]
        assert not any(event.get("type") == "error" for event in events)
        print(f"PASS: OpenCode 1.19.6 standalone={standalone} loopback SSE and config restoration")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tokenfold", required=True, type=Path)
    parser.add_argument("--opencode", required=True, type=Path)
    args = parser.parse_args()
    if {name for _, name in socket.if_nameindex()} != {"lo"}:
        parser.error("requires a loopback-only network namespace")
    opencode = args.opencode.resolve(strict=True)
    if opencode.name != "opencode":
        parser.error("expected the native executable named opencode")
    for standalone in (False, True):
        qualify(args.tokenfold.resolve(strict=True), opencode, standalone)
