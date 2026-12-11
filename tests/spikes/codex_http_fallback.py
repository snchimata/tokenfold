"""Check a stock Codex Responses turn against an isolated loopback fixture."""

import argparse
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from threading import Thread

from claude_compaction_loopback import provider_only


ANSWER = "tokenfold-offline-ok"
FIXTURE_KEY = "tokenfold-fixture-only"


def response_events(model):
    text = {"type": "output_text", "text": ANSWER, "annotations": []}
    item = {"id": "msg_fixture", "type": "message", "role": "assistant", "status": "completed", "content": [text]}
    response = {
        "id": "resp_fixture", "object": "response", "created_at": 1, "model": model,
        "status": "completed", "output": [item], "usage": {
            "input_tokens": 10, "output_tokens": 5, "total_tokens": 15,
            "input_tokens_details": {"cached_tokens": 0}, "output_tokens_details": {"reasoning_tokens": 0},
        },
    }
    for event in (
        {"type": "response.created", "response": {**response, "output": [], "status": "in_progress"}},
        {"type": "response.output_item.added", "output_index": 0, "item": {**item, "content": []}},
        {"type": "response.output_text.delta", "item_id": item["id"], "output_index": 0, "content_index": 0, "delta": ANSWER},
        {"type": "response.output_item.done", "output_index": 0, "item": item},
        {"type": "response.completed", "response": response},
    ):
        yield b"data: " + json.dumps(event).encode() + b"\n\n"


def probe(codex, tokenfold):
    events = []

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
            model = json.loads(self.rfile.read(size))["model"]
            events.append("responses")
            self.reply(200, b"".join(response_events(model)), "text/event-stream")

    with (tempfile.TemporaryDirectory(prefix="tokenfold-codex-") as temp,
          ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server,
          tempfile.TemporaryFile(mode="w+", encoding="utf8") as proxy_log):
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
                "OPENAI_API_KEY": FIXTURE_KEY, "CODEX_API_KEY": FIXTURE_KEY,
                "TOKENFOLD_PROXY_NO_ENV_PROXY": "true", "TOKENFOLD_ANALYTICS_ENABLED": "false",
            })
            ingress = provider_only(tokenfold, temp, env, base, stderr=proxy_log) if tokenfold else nullcontext(base)
            with ingress as endpoint:
                # Place the routing override on exec itself; the parent-level -c can be discarded.
                command = [
                    str(codex), "exec", "-c", f'openai_base_url="{endpoint}/v1"',
                    "--ignore-user-config", "--skip-git-repo-check", "--ephemeral", "--json",
                    "--model", "gpt-5.4", "--disable", "apps",
                    "--sandbox", "read-only", "-c", 'model_provider="openai"',
                    "-c", "analytics.enabled=false", "-c", "check_for_update_on_startup=false",
                    "-c", 'web_search="disabled"', "Reply with the fixture answer; use no tools.",
                ]
                try:
                    result = subprocess.run(command, cwd=temp, env=env, stdin=subprocess.DEVNULL,
                                            timeout=25, capture_output=True, text=True, encoding="utf8")
                except subprocess.TimeoutExpired as error:
                    raise AssertionError(f"Codex probe timed out: {events}, {error.stdout!r}, {error.stderr!r}") from None
            if tokenfold:
                proxy_log.seek(0)
                assert any(line.startswith("GET /v1/responses -> 426 ") for line in proxy_log), "Codex did not negotiate a local 426"
        finally:
            server.shutdown()
            worker.join()
    assert result.returncode == 0, f"exit {result.returncode}: {result.stdout[-2500:]}\n{result.stderr[-2500:]}\n{events}"
    assert ANSWER in result.stdout and '"type":"turn.completed"' in result.stdout, result.stdout[-2500:]
    transport = [event for event in events if event in {"websocket", "responses"}]
    assert transport and transport[-1] == "responses", transport
    if tokenfold:
        assert "websocket" not in transport, transport
    else:
        assert transport[0] == "websocket", transport
    print(json.dumps({"provider": "openai", "proxy": bool(tokenfold), "upstream": transport,
                      "blocked_other_connects": events.count("denied_connect"), "completed": True}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--tokenfold", type=Path, help="Use the tokenfold-proxy binary beside this CLI")
    args = parser.parse_args()
    if not args.codex:
        parser.error("Codex executable not found")
    codex = args.codex.resolve()
    print(subprocess.check_output([str(codex), "--version"], text=True).strip(), flush=True)
    probe(codex, args.tokenfold.resolve() if args.tokenfold else None)
