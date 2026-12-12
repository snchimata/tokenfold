"""Serial loopback pilot for the proxy compression byte limit; not a hosted gate."""

import argparse
from contextlib import suppress
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
from queue import Queue
import statistics
import subprocess
import tempfile
from threading import Thread
from time import perf_counter


class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def handle(self):
        # The proxy is stopped while its last upstream keep-alive may still be open.
        with suppress(ConnectionResetError, BrokenPipeError):
            super().handle()

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b"{}")

    def log_message(self, *_):
        pass


def fixture(size):
    body = bytearray(b'{"model": "gpt-4o", "messages": [{"role": "user", '
                     b'"content": "Look up the selected record"}], "tools": [\n')
    count = 0
    while True:
        tool = json.dumps({
            "type": "function",
            "function": {
                "name": f"lookup_record_{count}",
                "description": "Looks up a record by ID and returns normalized fields.",
                "parameters": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {"id": {"type": "string"}, "verbose": {"type": "boolean"}},
                    "examples": [{"id": f"rec_{i:03}", "verbose": i % 2 == 0} for i in range(5)],
                },
            },
        }, indent=2).encode()
        if len(body) + len(tool) + 4 > size:
            break
        if count:
            body.extend(b",\n")
        body.extend(tool)
        count += 1
    body.extend(b"]}")
    return bytes(body).ljust(size, b" ")


def find_port(stderr, ports):
    for line in stderr:
        prefix = "tokenfold-proxy listening on 127.0.0.1:"
        if line.startswith(prefix):
            ports.put(int(line[len(prefix):].split()[0]))


def request(conn, body):
    start = perf_counter()
    conn.request("POST", "/v1/chat/completions", body, {"Content-Type": "application/json"})
    response = conn.getresponse()
    payload = response.read()
    elapsed = (perf_counter() - start) * 1000
    if response.status != 200 or payload != b"{}":
        raise RuntimeError(f"unexpected proxy response: HTTP {response.status}")
    if response.getheader("X-TokenFold-Skip-Reason") == "oversized":
        return elapsed, "oversized"
    if not response.getheader("X-TokenFold-Original-Tokens"):
        raise RuntimeError("the request did not reach compression")
    return elapsed, "processed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("proxy", type=Path)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--sizes-kib", type=int, nargs="+", default=[128, 256, 512, 1024, 2048])
    parser.add_argument("--cap", type=int, help="optional --max-compress-bytes for the tested build")
    args = parser.parse_args()
    if args.samples < 1 or any(size < 4 for size in args.sizes_kib):
        parser.error("use positive sample counts and sizes of at least 4 KiB")
    if args.cap is not None and args.cap < 0:
        parser.error("--cap must not be negative")

    with HTTPServer(("127.0.0.1", 0), Upstream) as upstream, tempfile.TemporaryDirectory() as cwd:
        Thread(target=upstream.serve_forever, daemon=True).start()
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
        env["TOKENFOLD_ANALYTICS_ENABLED"] = "false"
        config = Path(cwd) / "bench.toml"
        config.write_text("", encoding="utf-8")
        command = [str(args.proxy.resolve()), "--bind", "127.0.0.1:0", "--workers", "1",
                   "--config", str(config), "--insecure-upstream", "--retrieval-backend", "memory",
                   "--upstream", f"http://127.0.0.1:{upstream.server_port}"]
        if args.cap is not None:
            command += ["--max-compress-bytes", str(args.cap)]
        with subprocess.Popen(command, cwd=cwd, env=env, stderr=subprocess.PIPE, text=True) as proxy:
            try:
                ports = Queue()
                Thread(target=find_port, args=(proxy.stderr, ports), daemon=True).start()
                conn = http.client.HTTPConnection("127.0.0.1", ports.get(timeout=10), timeout=30)
                try:
                    request(conn, fixture(4 * 1024))  # warm tokenizer and sockets
                    for size in args.sizes_kib:
                        body = fixture(size * 1024)
                        runs = [request(conn, body) for _ in range(args.samples)]
                        if any(decision != runs[0][1] for _, decision in runs):
                            raise RuntimeError("identical requests reached different proxy paths")
                        samples = sorted(elapsed for elapsed, _ in runs)
                        p95 = samples[(len(samples) * 95 + 99) // 100 - 1]
                        print(f"{len(body):>8} bytes  {runs[0][1]:>9}  "
                              f"p50 {statistics.median(samples):8.2f} ms  p95 {p95:8.2f} ms", flush=True)
                finally:
                    conn.close()
            finally:
                proxy.terminate()
                proxy.wait(timeout=5)
                upstream.shutdown()


if __name__ == "__main__":
    main()
