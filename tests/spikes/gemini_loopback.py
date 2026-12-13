"""Verify Gemini CLI 0.73.0 API-key routing in a Linux loopback-only namespace."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import socket
from tempfile import TemporaryDirectory
from threading import Thread

from claude_stream_loopback import run_launcher


KEY = "synthetic-gemini-loopback-only"
MODEL = "gemini-2.5-flash"
PROMPT = "Reply to fixture note 847. Do not use tools."
ANSWER = "tokenfold-a21-stream-ok"


def qualify(cli, gemini, vertex):
    prefix = "/v1beta1/publishers/google/models/" if vertex else "/v1beta/models/"
    requests = []

    class Fixture(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            route = re.fullmatch(
                re.escape(prefix) + r"([^/?]+):(generateContent|streamGenerateContent\?alt=sse)",
                self.path,
            )
            size = int(self.headers.get("Content-Length", "0"))
            if not route or not 0 < size <= 2**20 or self.headers.get("x-goog-api-key") != KEY:
                requests.append((False, bool(route), size, self.headers.get("x-goog-api-key") == KEY))
                self.send_error(400)
                return
            body = json.loads(self.rfile.read(size))
            stream = route[2].startswith("stream")
            requests.append((route[1], stream, PROMPT in json.dumps(body.get("contents"))))
            response = {
                "candidates": [{
                    "index": 0, "finishReason": "STOP",
                    "content": {"role": "model", "parts": [{"text": ANSWER if stream else "ok"}]},
                }],
                "usageMetadata": {"promptTokenCount": 8, "candidatesTokenCount": 4, "totalTokenCount": 12},
                "modelVersion": route[1],
            }
            payload = json.dumps(response).encode()
            if stream:
                payload = b"data: " + payload + b"\n\n"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    with TemporaryDirectory(prefix="tf-gemini-") as tmp, \
            ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        home = Path(tmp) / "home"
        home.mkdir()
        project = Path(tmp) / "project"
        project.mkdir()
        env = dict(
            HOME=str(home), PATH=f"{gemini.parent}:{os.environ['PATH']}", CI="true",
            TOKENFOLD_DATA_DIR=str(home / "data"), TOKENFOLD_CONFIG_DIR=str(home / "config"),
            TOKENFOLD_ANALYTICS_ENABLED="false", TOKENFOLD_PROXY_WORKERS="1",
            GEMINI_CLI_TRUST_WORKSPACE="true", GEMINI_TELEMETRY_ENABLED="false", NO_PROXY="127.0.0.1",
        )
        if vertex:
            env.update(GOOGLE_GENAI_USE_VERTEXAI="true", GOOGLE_API_KEY=KEY, GOOGLE_CLOUD_LOCATION="global")
        else:
            # 0.73.0 infers gateway auth from a base URL unless the API key mode is selected.
            (home / ".gemini").mkdir()
            (home / ".gemini/settings.json").write_text(json.dumps({
                "security": {"auth": {"selectedType": "gemini-api-key"}}
            }), encoding="utf-8")
            env["GEMINI_API_KEY"] = KEY
        version = run_launcher([str(gemini), "--version"], project, env, timeout=30)
        assert version.returncode == 0 and version.stdout.strip() == "0.73.0", version.stdout
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            proc = run_launcher([
                str(cli), "launch", "gemini", "--stateless",
                "--upstream", f"http://127.0.0.1:{server.server_port}",
                "--", "-m", MODEL, "-p", PROMPT, "--output-format", "json",
            ], project, env, timeout=90)
        finally:
            server.shutdown()
            thread.join()
        if proc.returncode or any(event[0] is False for event in requests):
            raise RuntimeError(f"exit={proc.returncode} requests={requests!r} {proc.stderr[-600:]} {proc.stdout[-600:]}")
        assert requests.count((MODEL, True, True)) == 1, requests
        records = [json.loads(line.removeprefix("tokenfold.measurement "))
                   for line in proc.stderr.splitlines() if line.startswith("tokenfold.measurement ")]
        assert len(records) == len(requests)
        for record in records:
            assert record["provider_label"] == "gemini"
            assert record["provider_usage"] == {"prompt_tokens": 8, "completion_tokens": 4, "total_tokens": 12}
        result = json.loads(proc.stdout)
        assert not result.get("error") and result["response"].strip() == ANSWER, proc.stdout[-600:]
        print(f"PASS: Gemini CLI 0.73.0 loopback vertex={vertex} API key, SSE and usage; requests={requests}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tokenfold", required=True, type=Path)
    parser.add_argument("--gemini", required=True, type=Path)
    args = parser.parse_args()
    if not __debug__ or {name for _, name in socket.if_nameindex()} != {"lo"}:
        parser.error("requires assertions enabled and a loopback-only network namespace")
    if args.gemini.name != "gemini" or not args.gemini.is_file():
        parser.error("expected the executable named gemini")
    for vertex in (False, True):
        qualify(args.tokenfold.resolve(strict=True), args.gemini.absolute(), vertex)
