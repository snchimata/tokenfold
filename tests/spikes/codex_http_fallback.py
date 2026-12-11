"""Check a stock Codex Responses turn against an isolated loopback fixture."""

import argparse
from contextlib import nullcontext
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import tempfile
from threading import Thread

from claude_compaction_loopback import provider_only


ANSWER = "tokenfold-offline-ok"
FIXTURE_KEY = "tokenfold-fixture-only"
PROMPTS = ["Reply to fixture first-note-37; use no tools.", "Reply to fixture resume-note-42; use no tools."]


def response_events(model, turn):
    text = {"type": "output_text", "text": ANSWER, "annotations": []}
    item = {"id": f"msg_fixture_{turn}", "type": "message", "role": "assistant", "status": "completed", "content": [text]}
    response = {
        "id": f"resp_fixture_{turn}", "object": "response", "created_at": 1, "model": model,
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


def probe(codex, tokenfold, launcher=False):
    prompts = ["review", PROMPTS[1]] if launcher else PROMPTS
    events = []
    received_prompts = []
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
            body = json.loads(self.rfile.read(size))
            texts = (part.get("text") for item in body["input"] if item.get("role") == "user"
                     for part in item.get("content", []) if part.get("type") == "input_text")
            received_prompts.append(tuple(prompts.index(text) for text in texts if text in prompts))
            events.append("responses")
            self.reply(200, b"".join(response_events(body["model"], len(received_prompts))), "text/event-stream")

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
            auth_path = Path(temp) / "codex/auth.json"
            auth_before = b'{"auth_mode":"apikey","OPENAI_API_KEY":"unused-stored-fixture"}\n'
            auth_path.write_bytes(auth_before)
            config_before = config_path.read_bytes()
            common = [
                "--skip-git-repo-check", "--json", "--model", "gpt-5.4", "--sandbox", "read-only",
            ]
            for i, prompt in enumerate(prompts):
                before_events, before_prompts = len(events), len(received_prompts)
                forwarded = ["e" if i else "exec", *common, *(["resume", "--last"] if i else []),
                             *(["--"] if launcher and not i else []), prompt]
                with tempfile.TemporaryFile(mode="w+", encoding="utf8") as proxy_log:
                    ingress = provider_only(tokenfold, temp, env, base, stderr=proxy_log) if tokenfold and not launcher else nullcontext(base)
                    with ingress as endpoint:
                        if launcher:
                            command = [str(tokenfold), "launch", "codex", "--upstream", base, "--", *forwarded]
                        elif tokenfold:
                            preview = subprocess.check_output([
                                str(tokenfold), "launch", "codex", "--dry-run", "--stateless", "--upstream", base,
                                "--", *forwarded,
                            ], cwd=temp, env={**env, "TOKENFOLD_PORT": endpoint.rsplit(":", 1)[1]}, text=True, timeout=5)
                            route = json.loads(preview)["argv"]
                            assert route[0] == forwarded[0], route
                            command = [str(codex), *route, *forwarded[1:]]
                        else:
                            route = [forwarded[0], "-c", 'model_provider="openai"', "-c", f'openai_base_url="{endpoint}/v1"']
                            command = [str(codex), *route, *forwarded[1:]]
                        try:
                            result = subprocess.run(command, cwd=temp, env=env,
                                                    stdin=subprocess.DEVNULL, timeout=25, capture_output=True,
                                                    text=True, encoding="utf8")
                        except subprocess.TimeoutExpired as error:
                            raise AssertionError(f"Codex probe timed out: {events}, {error.stdout!r}, {error.stderr!r}") from None
                    if launcher:
                        assert "GET /v1/responses -> 426 " in result.stderr, result.stderr
                        bound = re.search(r"tokenfold-proxy listening on 127\.0\.0\.1:(\d+)", result.stderr)
                        assert bound, result.stderr
                        with socket.socket() as check:
                            check.settimeout(1)
                            assert check.connect_ex(("127.0.0.1", int(bound[1]))) != 0, "owned proxy outlived launcher"
                        assert not (Path(temp) / "tokenfold/run").exists(), "stateless launcher wrote a run registry"
                    elif tokenfold:
                        proxy_log.seek(0)
                        assert any(line.startswith("GET /v1/responses -> 426 ") for line in proxy_log), "Codex did not negotiate a local 426"
                assert result.returncode == 0, f"exit {result.returncode}: {result.stdout[-2500:]}\n{result.stderr[-2500:]}\n{events}"
                assert ANSWER in result.stdout and '"type":"turn.completed"' in result.stdout, result.stdout[-2500:]
                assert tuple(range(i + 1)) in received_prompts[before_prompts:], received_prompts
                transport = [event for event in events[before_events:] if event in {"websocket", "responses"}]
                assert transport and transport[0] == ("responses" if tokenfold else "websocket"), transport
                assert transport[-1] == "responses", transport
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
            assert auth_path.read_bytes() == auth_before and config_path.read_bytes() == config_before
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
    print(json.dumps({"provider": "openai", "proxy": bool(tokenfold), "launcher": launcher, "upstream": transport,
                      "blocked_other_connects": events.count("denied_connect"), "resumed": True, "completed": True}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex", type=Path, default=shutil.which("codex"))
    parser.add_argument("--tokenfold", type=Path, help="Use the tokenfold-proxy binary beside this CLI")
    parser.add_argument("--launcher", action="store_true", help="Run the real Tokenfold launcher rather than its preview")
    args = parser.parse_args()
    if not args.codex:
        parser.error("Codex executable not found")
    if args.launcher and not args.tokenfold:
        parser.error("--launcher requires --tokenfold")
    codex = args.codex.resolve()
    print(subprocess.check_output([str(codex), "--version"], text=True).strip(), flush=True)
    probe(codex, args.tokenfold.resolve() if args.tokenfold else None, args.launcher)
