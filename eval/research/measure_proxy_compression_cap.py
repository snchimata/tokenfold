"""Serial loopback pilot for the proxy compression byte limit; not a hosted gate."""

import argparse
from contextlib import suppress
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer, ThreadingHTTPServer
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
    # Separate header/body writes on pooled connections otherwise incur delayed ACK waits.
    disable_nagle_algorithm = True

    def handle(self):
        # The proxy is stopped while its last upstream keep-alive may still be open.
        with suppress(ConnectionResetError, BrokenPipeError):
            super().handle()

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.last = self.path, body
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


def request(conn, body, route="/v1/chat/completions", *, matrix=False):
    headers = {"Content-Type": "application/json"}
    if matrix and route.startswith("/v1beta/"):
        # Stable Gemini replay is scoped to one caller and one append-only history per size.
        headers["X-TokenFold-Session-Id"] = f"matrix-{len(body)}"
        headers["X-Goog-Api-Key"] = "fixture-only"
    start = perf_counter()
    conn.request("POST", route, body, headers)
    response = conn.getresponse()
    payload = response.read()
    elapsed = (perf_counter() - start) * 1000
    if response.status != 200 or payload != b"{}":
        raise RuntimeError(f"unexpected proxy response: HTTP {response.status}")
    if matrix:
        return elapsed, (response.getheader("X-TokenFold-Skip-Reason")
                         or response.getheader("X-TokenFold-Status") or "unmarked")
    if response.getheader("X-TokenFold-Skip-Reason") == "oversized":
        return elapsed, "oversized"
    if not response.getheader("X-TokenFold-Original-Tokens"):
        raise RuntimeError("the request did not reach compression")
    return elapsed, "processed"


def percentiles(values):
    ordered = sorted(values)
    return {"p50_ms": statistics.median(ordered),
            "p95_ms": ordered[(len(ordered) * 95 + 99) // 100 - 1]}


def route_matrix(upstream, proxy_port, pid, samples):
    from proxy_latency_fixtures import ROUTES, fixture_pair

    def measure(port):
        # One new client connection on either leg. The proxy may pool its upstream.
        upstream.last = None
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
        try:
            elapsed, decision = request(conn, body, route, matrix=True)
        finally:
            conn.close()
        if not upstream.last or upstream.last[0] != route:
            raise RuntimeError("request did not reach the expected loopback route")
        forwarded = upstream.last[1]
        expected = "compressed" if size <= 100_000 else "oversized"
        if port == proxy_port and decision != expected:
            raise RuntimeError(f"{route} {size}: expected {expected}, got {decision}")
        if forwarded != (compact if port == proxy_port and expected == "compressed" else body):
            raise RuntimeError(f"{route} {size}: unexpected forwarded bytes on {decision} leg")
        return elapsed, decision, len(forwarded)

    for route in ROUTES:
        for size in (1_000, 100_000, 1_000_000, 10_000_000):
            body, compact = fixture_pair(route, size)
            if len(body) != size:
                raise RuntimeError("incorrect fixture size")
            measure(upstream.server_port)
            measure(proxy_port)
            direct, proxied, decisions, forwarded = [], [], [], []
            for index in range(samples):
                # Counterbalance order; compute paired deltas, not differences of percentiles.
                ports = (upstream.server_port, proxy_port)
                pair = {port: measure(port) for port in (ports if index % 2 else reversed(ports))}
                direct.append(pair[upstream.server_port][0])
                elapsed, decision, sent = pair[proxy_port]
                proxied.append(elapsed)
                decisions.append(decision)
                forwarded.append(sent)
            status = Path(f"/proc/{pid}/status")
            peak = None
            if status.exists():
                peak = next(int(line.split()[1]) * 1024 for line in status.read_text().splitlines()
                            if line.startswith("VmHWM:"))
            print(json.dumps({
                "route": route, "input_bytes": size, "samples": samples,
                "direct": percentiles(direct), "proxy": percentiles(proxied),
                "paired_overhead": percentiles([p - d for p, d in zip(proxied, direct)]),
                "decisions": sorted(set(decisions)), "forwarded_bytes": sorted(set(forwarded)),
                "process_peak_rss_bytes_so_far": peak,
            }), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("proxy", type=Path)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--sizes-kib", type=int, nargs="+", default=None)
    parser.add_argument("--cap", type=int, help="optional --max-compress-bytes for the tested build")
    parser.add_argument("--route-matrix", action="store_true",
                        help="paired direct/proxy measurements at 1 KB to 10 MB, JSONL")
    args = parser.parse_args()
    if args.route_matrix and (args.cap is not None or args.sizes_kib is not None):
        parser.error("--route-matrix uses the default cap and fixed decimal byte sizes")
    args.sizes_kib = args.sizes_kib or [128, 256, 512, 1024, 2048]
    if args.samples < 1 or any(size < 4 for size in args.sizes_kib):
        parser.error("use positive sample counts and sizes of at least 4 KiB")
    if args.cap is not None and args.cap < 0:
        parser.error("--cap must not be negative")

    server = ThreadingHTTPServer if args.route_matrix else HTTPServer
    with server(("127.0.0.1", 0), Upstream) as upstream, tempfile.TemporaryDirectory() as cwd:
        Thread(target=upstream.serve_forever, daemon=True).start()
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
        # The unprivileged CI namespace has no HOME. Keep run records off the host profile.
        env.update(TOKENFOLD_ANALYTICS_ENABLED="false", TOKENFOLD_DATA_DIR=str(Path(cwd) / "data"))
        config = Path(cwd) / "bench.toml"
        config.write_text("", encoding="utf-8")
        command = [str(args.proxy.resolve()), "--bind", "127.0.0.1:0", "--workers", "1",
                   "--config", str(config), "--insecure-upstream", "--retrieval-backend", "memory",
                   "--no-env-proxy", "--upstream", f"http://127.0.0.1:{upstream.server_port}"]
        if args.route_matrix:
            command += ["--route", f"/v1beta=http://127.0.0.1:{upstream.server_port},name=google,provider=gemini"]
        else:
            # The original schema-cap pilot predates stable tool-result-only compression.
            command += ["--cache-mode", "token", "--envelope-minify"]
        if args.cap is not None:
            command += ["--max-compress-bytes", str(args.cap)]
        with subprocess.Popen(command, cwd=cwd, env=env, stderr=subprocess.PIPE, text=True) as proxy:
            try:
                ports = Queue()
                Thread(target=find_port, args=(proxy.stderr, ports), daemon=True).start()
                port = ports.get(timeout=10)
                if args.route_matrix:
                    return route_matrix(upstream, port, proxy.pid, args.samples)
                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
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
