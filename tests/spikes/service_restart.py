"""Exercise an already installed disposable service inside the isolated Linux fixture."""
import http.client
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import socket
import subprocess
import sys
import threading
import time


FIRST = b"data: first\n\n"
LAST = b"data: [DONE]\n\n"
release = threading.Event()


class Fixture(BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(FIRST if self.server is old else b"data: replacement\n\n")
        if self.server is old and not release.wait(20):
            return
        self.wfile.write(LAST)


def configure(server):
    config.write_text(f'[proxy]\nupstream="http://127.0.0.1:{server.server_port}"\n'
                      '[analytics]\nenabled=false\n')


def request():
    deadline = time.monotonic() + 15
    while True:
        client = http.client.HTTPConnection("127.0.0.1", 8787, timeout=20)
        try:
            client.connect()
            break
        except ConnectionRefusedError:
            if time.monotonic() >= deadline:
                raise
            time.sleep(.05)
    client.request("POST", "/v1/chat/completions",
                   b'{"model":"fixture","messages":[],"stream":true}',
                   {"Content-Type": "application/json", "Connection": "close"})
    response = client.getresponse()
    if response.status != 200:
        # Report only known local causes, never echo manager or provider data.
        with response:
            reason = {
                b'{"error":"compression configuration unavailable"}': "compression config",
                b'{"error":"compression safety fallback failed"}': "safety fallback",
                b'{"error":"proxy request stopped"}': "worker stopped",
            }.get(response.read(128), "unknown")
        raise AssertionError((response.status, reason))
    return response


if __name__ == "__main__":
    if not __debug__ or socket.if_nameindex() != [(1, "lo")]:
        sys.exit("requires an isolated loopback-only guest with assertions enabled")
    config = Path.home() / ".config/tokenfold/tokenfold.toml"
    original = config.read_bytes()
    service = [sys.argv[1], "service"]
    with HTTPServer(("127.0.0.1", 0), Fixture) as old, HTTPServer(("127.0.0.1", 0), Fixture) as new:
        for server in (old, new):
            threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            configure(old)
            subprocess.run(service + ["start"], check=True, timeout=20)
            with request() as stream:
                assert stream.read(len(FIRST)) == FIRST
                configure(new)
                with subprocess.Popen(service + ["restart"]) as restart:
                    try:
                        deadline = time.monotonic() + 7
                        while subprocess.check_output([
                            "systemctl", "--user", "show", "tokenfold.service",
                            "-p", "ActiveState", "--value",
                        ], timeout=4).strip() != b"deactivating":
                            assert restart.poll() is None and time.monotonic() < deadline
                            time.sleep(.05)
                        # Hold past the accept loop's shutdown poll, not just the first chunk.
                        time.sleep(.5)
                        assert restart.poll() is None
                    finally:
                        release.set()
                    assert stream.read() == LAST
                    assert restart.wait(timeout=20) == 0
            with request() as fresh:
                assert fresh.read() == b"data: replacement\n\n" + LAST
            print("PASS: service restart drained live SSE and reloaded the configured upstream")
        finally:
            release.set()
            config.write_bytes(original)
