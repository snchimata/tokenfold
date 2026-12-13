"""Check named and prefix Vertex HTTPS paths in a capability-free loopback namespace."""
import argparse
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import queue
import re
import socket
import ssl
import subprocess
import sys
import tempfile
import threading

REGION = "fictional-tokenfold999999999999999999999999999999"
AUTHORITY = f"{REGION}-aiplatform.googleapis.com"
ROUTE = f"/v1/projects/fixture-project-98/locations/{REGION}"
TARGET = ROUTE + "/publishers/google/models/fixture-model:generateContent"
FIXTURE_AUTH = "Bearer synthetic-vertex-sealed-happy-path"
REQUEST = b'{"contents":[{"role":"user","parts":[{"text":"fixture only"}]}]}'
RESPONSE = b'{"candidates":[{"content":{"role":"model","parts":[{"text":"fixture-ok"}]}}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2,"totalTokenCount":6}}'
MODES = ("named", "prefix")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def require_sealed_network(parent):
    if not __debug__ or not sys.platform.startswith("linux"):
        raise SystemExit("Require Linux and Python assertions enabled")
    if not re.fullmatch(r"net:\[\d+\]", parent) or os.readlink("/proc/self/ns/net") == parent:
        raise SystemExit("Require a separate loopback-only network namespace")
    # Read namespace-scoped procfs instead of opening a socket to check isolation.
    interfaces = {line.split(":")[0].strip() for line in Path("/proc/net/dev").read_text().splitlines()[2:]}
    assert interfaces == {"lo"}, "unexpected network interface"
    status = dict(line.split(":", 1) for line in Path("/proc/self/status").read_text().splitlines())
    assert all(int(status[key], 16) == 0 for key in ("CapEff", "CapBnd", "CapInh", "CapAmb", "CapPrm")), "unexpected capabilities"
    assert status["NoNewPrivs"].strip() == "1", "require no-new-privs"
    v4 = [line.split() for line in Path("/proc/net/route").read_text().splitlines()[1:]]
    assert all(row[0] == "lo" and row[1] != "00000000" for row in v4), "unexpected IPv4 route"
    v6 = [line.split() for line in Path("/proc/net/ipv6_route").read_text().splitlines()]
    # Linux emits an unreachable IPv6 ::/0 entry even in an isolated namespace.
    assert all(row[-1] == "lo" and (row[1] != "00" or int(row[8], 16) & 0x200) for row in v6), "unexpected IPv6 route"


def make_fixture_ca(work):
    def openssl(*args):
        subprocess.run(["/usr/bin/openssl", *args], cwd=work,
                       stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                       timeout=5, check=True)
    openssl("req","-x509","-newkey","rsa:2048","-nodes","-days","2","-subj","/CN=Sealed Vertex test CA",
            "-addext","basicConstraints=critical,CA:TRUE","-addext","keyUsage=critical,keyCertSign",
            "-keyout","ca.key","-out","ca.pem")
    openssl("req","-new","-newkey","rsa:2048","-nodes","-subj","/CN=Fictional Vertex fixture","-keyout","fixture.key","-out","fixture.csr")
    (work/"fixture.ext").write_text(f"basicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:{AUTHORITY}\n",encoding="ascii")
    openssl("x509","-req","-days","2","-in","fixture.csr","-CA","ca.pem","-CAkey","ca.key","-CAcreateserial",
            "-extfile","fixture.ext","-out","fixture.pem")


class Receiver(http.server.BaseHTTPRequestHandler):
    """A single synthetic origin; no forward, dial, redirect or fallback behavior."""
    protocol_version = "HTTP/1.1"
    checked = False

    def log_message(self, *args):
        return

    def do_POST(self):
        assert self.path == TARGET, "unexpected fixture path"
        assert self.headers.get_all("Authorization") == [FIXTURE_AUTH], "missing or different operator-bound fixture header"
        assert self.headers.get("Host") in (AUTHORITY, f"{AUTHORITY}:443"), "unexpected fixture Host"
        assert self.headers.get_content_type() == "application/json"
        assert not any(k.lower().startswith("x-tokenfold-") for k in self.headers.keys()), "proxy control header crossed boundary"
        assert self.headers.get_all("Content-Length") == [str(len(REQUEST))], "unexpected fixture framing"
        assert not self.headers.get("Transfer-Encoding")
        assert self.rfile.read(len(REQUEST)) == REQUEST, "fixture request body changed"
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(RESPONSE)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(RESPONSE)
        self.wfile.flush()
        self.close_connection = True
        self.checked = True


def receive(listener, work, results):
    """Only the fixed fictional CONNECT authority is accepted; there is no dial or relay."""
    try:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(work / "fixture.pem", work / "fixture.key")
        sni_seen = []

        def check_sni(_, name, _ctx):
            if name != AUTHORITY:
                return ssl.ALERT_DESCRIPTION_UNRECOGNIZED_NAME
            sni_seen.append(name)
            return None

        ctx.set_servername_callback(check_sni)
        for _ in MODES:
            conn, peer = listener.accept()
            assert peer[0] == "127.0.0.1"
            with conn:
                conn.settimeout(5)
                with conn.makefile("rb", buffering=0) as head:
                    expected = f"CONNECT {AUTHORITY}:443 HTTP/1.1\r\n".encode("ascii")
                    assert head.readline(1024) == expected, "unexpected CONNECT authority"
                    headers = http.client.parse_headers(head)
                    assert headers.get("Authorization") is None and headers.get("Proxy-Authorization") is None
                conn.sendall(b"HTTP/1.1 200 Connection established\r\n\r\n")
                with ctx.wrap_socket(conn, server_side=True) as tunnel:
                    assert sni_seen == [AUTHORITY]
                    sni_seen.clear()
                    negotiated = tunnel.version()
                    assert Receiver(tunnel, peer, None).checked, "no successful fixture POST"
                results.put(negotiated)
    except Exception as exc:
        results.put(exc)


def qualify(binary, expected):
    data = binary.read_bytes()
    assert sha(data) == expected, "proxy does not match the verified artifact SHA-256"
    with tempfile.TemporaryDirectory(prefix="tokenfold-vertex-sealed-") as td:
        work = Path(td)
        # Execute a private copy of the exact bytes checked above.
        proxy = work / "tokenfold-proxy"
        proxy.write_bytes(data)
        proxy.chmod(0o700)
        make_fixture_ca(work)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(6)
            gateway = listener.getsockname()[1]
            results = queue.Queue()
            receiver = threading.Thread(target=receive, args=(listener, work, results), daemon=True)
            receiver.start()
            env = {"PATH": os.defpath, "HOME": td, "XDG_DATA_HOME": td, "XDG_CONFIG_HOME": td,
                   "XDG_STATE_HOME": td, "TOKENFOLD_ANALYTICS_ENABLED": "false",
                   "TOKENFOLD_SEALED_VERTEX_FIXTURE_AUTH": FIXTURE_AUTH}
            command = [str(proxy), "--bind", "127.0.0.1:0", "--upstream", "https://unused-default.invalid",
                       "--route", f"{ROUTE}=vertex,name=sealed-vertex", "--route-header",
                       "sealed-vertex:Authorization=ENV:TOKENFOLD_SEALED_VERTEX_FIXTURE_AUTH",
                       "--http-proxy", f"http://127.0.0.1:{gateway}", "--ca-bundle", str(work / "ca.pem"),
                       "--no-env-proxy", "--stateless", "--no-compress"]
            with subprocess.Popen(command, env=env, cwd=work, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True) as proc:
                ready = queue.Queue()

                def watch_start():
                    for line in proc.stderr:
                        match = re.search(r"tokenfold-proxy listening on 127\.0\.0\.1:(\d{1,5}) -> ", line)
                        if match:
                            ready.put(int(match.group(1)))
                            return
                    ready.put(None)

                threading.Thread(target=watch_start, daemon=True).start()
                try:
                    port = ready.get(timeout=5)
                    assert port is not None, "proxy did not bind the sealed loopback fixture"
                    evidence = []
                    for mode in MODES:
                        client = http.client.HTTPConnection("127.0.0.1", port, timeout=6)
                        headers = {"Content-Type": "application/json", "Connection": "close"}
                        if mode == "named":
                            headers["X-TokenFold-Upstream"] = "sealed-vertex"
                        try:
                            client.request("POST", TARGET, REQUEST, headers=headers)
                            response = client.getresponse()
                            assert response.status == 200 and response.getheader("Content-Type") == "application/json"
                            assert response.read(len(RESPONSE) + 1) == RESPONSE, "Vertex response bytes changed"
                        finally:
                            client.close()
                        tls = results.get(timeout=6)
                        if isinstance(tls, Exception):
                            raise tls
                        evidence.append({"route": mode, "status": 200, "tls": tls, "response_bytes": len(RESPONSE)})
                    receiver.join(timeout=2)
                    assert not receiver.is_alive() and results.empty()
                    print(json.dumps({"proxy_sha256": expected, "loopback_only": True, "cases": evidence}))
                finally:
                    if proc.poll() is None:
                        proc.terminate()
                        try:
                            proc.wait(timeout=2)
                        except subprocess.TimeoutExpired:
                            proc.kill()
                            proc.wait(timeout=2)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--proxy", required=True, type=Path, help="exact verified native Linux proxy binary")
    parser.add_argument("--sha256", required=True, help="SHA-256 from the trusted build or release manifest")
    parser.add_argument("--parent-netns", required=True, help="readlink /proc/self/ns/net outside the new namespace")
    args = parser.parse_args()
    require_sealed_network(args.parent_netns)
    if not args.proxy.is_absolute() or not re.fullmatch(r"[0-9a-fA-F]{64}", args.sha256):
        parser.error("provide an absolute proxy binary path and its 64-digit SHA-256")
    qualify(args.proxy, args.sha256.lower())
