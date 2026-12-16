"""Exercise a local container image against a temporary HTTPS origin."""

from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from queue import Queue
import re
import ssl
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, sleep


BODY = b'{"data":[]}'


@contextmanager
def https_fixture(ca):
    def openssl(*args):
        subprocess.run(['openssl', *args], cwd=ca.parent, check=True, timeout=10,
                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

    openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
            '-subj', '/CN=Tokenfold rehearsal CA',
            '-addext', 'basicConstraints=critical,CA:TRUE',
            '-addext', 'keyUsage=critical,keyCertSign',
            '-keyout', 'ca.key', '-out', ca.name)
    openssl('req', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=127.0.0.1',
            '-keyout', 'leaf.key', '-out', 'leaf.csr')
    extensions = ca.with_name('leaf.ext')
    extensions.write_text('subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n',
                          encoding='ascii')
    openssl('x509', '-req', '-days', '1', '-in', 'leaf.csr', '-CA', ca.name,
            '-CAkey', 'ca.key', '-set_serial', '1', '-extfile', extensions.name,
            '-out', 'leaf.pem')
    ca.chmod(0o644)  # Only this public certificate is mounted for the non-root proxy.
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(ca.with_name('leaf.pem'), ca.with_name('leaf.key'))
    events = Queue()

    class Server(HTTPServer):
        def get_request(self):
            conn, addr = super().get_request()
            try:
                conn.settimeout(3)
                return context.wrap_socket(conn, server_side=True), addr
            except OSError as error:
                if isinstance(error, ssl.SSLError):
                    events.put(('tls', error.reason))
                conn.close()
                raise

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            events.put(('http', self.command, self.path))
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(BODY)))
            self.end_headers()
            self.wfile.write(BODY)

        def log_message(self, *_args):
            pass

    with Server(('127.0.0.1', 0), Handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_port, events
        finally:
            server.shutdown()
            thread.join(timeout=3)


def proxy_exchange(image, name, upstream_port, ca=None):
    def docker(*args, check=True):
        return subprocess.run(['docker', *args], check=check, timeout=10, text=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout

    mount = ['--mount', f'type=bind,source={ca},destination=/rehearsal-ca.pem,readonly'] if ca else []
    trust = ['--ca-bundle', '/rehearsal-ca.pem'] if ca else []
    try:
        docker('run', '-d', '--name', name, '--pull', 'never', '--read-only', '--no-healthcheck',
               '--network', 'host', *mount, image, '--bind', '127.0.0.1:0',
               '--stateless', '--no-env-proxy', '--workers', '1', '--upstream-timeout-secs', '3',
               '--upstream', f'https://127.0.0.1:{upstream_port}', *trust)
        deadline = monotonic() + 15
        while monotonic() < deadline:
            logs = docker('logs', name)
            match = re.search(r'^tokenfold-proxy listening on 127\.0\.0\.1:(\d+) -> ', logs, re.M)
            if match:
                break
            sleep(0.1)
        else:
            raise RuntimeError(f'TLS rehearsal proxy did not publish a loopback bind: {logs}')

        client = HTTPConnection('127.0.0.1', int(match[1]), timeout=5)
        try:
            client.request('GET', '/v1/models')
            response = client.getresponse()
            return response.status, response.read(1024)
        finally:
            client.close()
    finally:
        docker('rm', '-f', name, check=False)


def main(image, name):
    with TemporaryDirectory(prefix='tokenfold-tls-') as scratch:
        ca = Path(scratch) / 'ca.pem'
        with https_fixture(ca) as (port, events):
            status, _ = proxy_exchange(image, name, port)
            failure = events.get(timeout=3)
            # The client may close after rejecting the certificate without delivering an alert.
            # EOF is only evidence here with 502, no origin HTTP, and the trusted-CA control below.
            refusals = {('tls', 'TLSV1_ALERT_UNKNOWN_CA'), ('tls', 'UNEXPECTED_EOF_WHILE_READING')}
            if status != 502 or failure not in refusals or not events.empty():
                raise RuntimeError(f'Expected untrusted CA rejection before HTTP, got {status}, {failure!r}')

            result = proxy_exchange(image, name, port, ca)
            request = events.get(timeout=3)
            if result != (200, BODY) or request != ('http', 'GET', '/v1/models') or not events.empty():
                raise RuntimeError(f'Expected one trusted HTTPS request, got {result!r}, {request!r}')
    print('Image loopback HTTPS smoke passed: untrusted chain rejected; mounted CA trusted.')


if __name__ == '__main__':
    main(*sys.argv[1:])
