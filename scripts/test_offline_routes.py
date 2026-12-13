"""Linux release smoke: trace attempted destinations, not just successful requests."""
import http.client
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def destinations(trace, allowed=None):
    count = 0
    for line in trace.read_text().splitlines():
        if "sa_family=AF_INET" not in line:
            continue
        count += 1
        if (allowed is None or line.count("sa_family=AF_INET") != 1
                or f'sin_port=htons({allowed}), sin_addr=inet_addr("127.0.0.1")' not in line):
            raise AssertionError("unexpected network destination in " + trace.name)
    return count


class Origin(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        if self.headers.get("X-Fixture-Redirect"):
            self.send_response(307)
            self.send_header("Location", "http://127.0.0.1:1/unconfigured")
        else:
            self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"{}")


def metrics(client, count):
    client.request("GET", "/metrics")
    response = client.getresponse()
    assert response.status == 200
    body = response.read()
    assert f"tokenfold_proxy_requests_processed_total {count}".encode() in body.splitlines()
    return body


def check(cli, proxy, root, promtool=None):
    trace = ["strace", "-f", "-qq", "-e", "trace=connect,sendto,sendmsg,sendmmsg", "-o"]
    env = dict(PATH=os.environ["PATH"], HOME=str(root), TOKENFOLD_DATA_DIR=str(root / "data"),
               TOKENFOLD_OFFLINE="1", TOKENFOLD_ANALYTICS_ENABLED="false")
    simulated = root / "simulate.trace"
    output = subprocess.run([*trace, simulated, cli, "simulate", "--format", "json"],
                            input=b'{ "items" : [1, 2, 3] }', stdout=subprocess.PIPE,
                            env=env, cwd=root, check=True, timeout=20)
    assert json.loads(output.stdout)["mode"] == "observe"
    assert destinations(simulated) == 0
    assert not (root / "data").exists()

    forwarded = root / "forward.trace"
    stderr = root / "proxy.log"
    with HTTPServer(("127.0.0.1", 0), Origin) as origin:
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        command = [*trace, forwarded, proxy, "--upstream", f"http://127.0.0.1:{origin.server_port}",
                   "--bind", "127.0.0.1:0", "--insecure-upstream", "--workers", "1", "--idle-exit-secs", "2"]
        with stderr.open("wb") as log, subprocess.Popen(
            command, stderr=log, stdin=subprocess.DEVNULL, cwd=root, env=env,
        ) as process:
            deadline = time.monotonic() + 15
            while not (ready := re.search(rb"tokenfold-proxy listening on 127\.0\.0\.1:(\d+)", stderr.read_bytes())):
                if process.poll() is not None or time.monotonic() > deadline:
                    raise AssertionError("proxy never became ready")
                time.sleep(0.05)
            client = http.client.HTTPConnection("127.0.0.1", int(ready[1]), timeout=10)
            try:
                client.request("GET", "/health")
                reply = client.getresponse()
                assert reply.status == 200 and json.loads(reply.read())
                assert destinations(forwarded) == 0
                if promtool:
                    empty = metrics(client, 0)
                for expected in (200, 307):
                    headers = {"Content-Type": "application/json"}
                    if expected == 307:
                        headers["X-Fixture-Redirect"] = "1"
                    client.request("POST", "/v1/chat/completions",
                                   b'{"model":"fixture","messages":[{"role":"user","content":"test"}]}',
                                   headers)
                    reply = client.getresponse()
                    assert reply.status == expected and reply.read() == b"{}"
                if promtool:
                    populated = metrics(client, 2)
            finally:
                client.close()
            assert process.wait(timeout=15) == 0
        origin.shutdown()
        if promtool:
            for scrape in (empty, populated):
                subprocess.run([promtool, "check", "metrics"], input=scrape, check=True, timeout=10)
            print("PASS: promtool checked empty and populated proxy metrics")
        assert destinations(forwarded, origin.server_port) > 0
        try:
            destinations(forwarded)
        except AssertionError:
            pass
        else:
            raise AssertionError("trace did not detect the positive control")
    print("PASS: no IP destinations for simulate/startup/health; only configured route; redirect not followed")


if __name__ == "__main__":
    if not __debug__ or os.getuid() == 0 or {name for _, name in socket.if_nameindex()} != {"lo"}:
        raise SystemExit("requires assertions and an unprivileged loopback-only Linux namespace")
    with tempfile.TemporaryDirectory() as directory:
        check(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True), Path(directory),
              Path(sys.argv[3]).resolve(strict=True) if len(sys.argv) > 3 else None)
