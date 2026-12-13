"""Offline Responses WebSocket wire checks. --self-test validates only the fixture."""

import argparse
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time

HOST = "127.0.0.1"
KEY = b"dGhlIHNhbXBsZSBub25jZQ=="
ACCEPT = b"s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
UPGRADE = b"Connection: Upgrade\r\nUpgrade: websocket\r\n"
REQUEST = b"GET /v1/responses HTTP/1.1\r\n"


def frame(op, data, mask=b""):
    assert len(data) < 126
    if mask:
        data = bytes(byte ^ mask[i % 4] for i, byte in enumerate(data))
    return bytes([op, len(data) | (128 if mask else 0)]) + mask + data


def head(stream):
    lines = []
    size = 0
    while True:
        line = stream.readline(16385)
        size += len(line)
        assert size <= 16384 and line.endswith(b"\r\n"), "invalid or incomplete HTTP head"
        if line == b"\r\n":
            return lines
        lines.append(line)


def verify_upgrade(lines, fields):
    for key, value in [(b"upgrade", b"websocket"), (b"connection", b"upgrade"), *fields]:
        values = [v.strip() for k, _, v in (line.partition(b":") for line in lines[1:])
                  if k.lower() == key]
        assert len(values) == 1, key
        actual = values[0] if key.startswith(b"sec-") else values[0].lower()
        assert actual == value, key


def exchange(client, origin, bad):
    with origin.makefile("rb") as upstream, client.makefile("rb") as downstream:
        lines = head(upstream)
        assert lines[0] == REQUEST
        assert not any(line.lstrip().lower().startswith(b"x-tokenfold-") for line in lines)
        verify_upgrade(lines, [(b"sec-websocket-version", b"13"), (b"sec-websocket-key", KEY)])
        accept = b"X" + ACCEPT[1:] if bad else ACCEPT
        greeting = frame(0x01, b"hel") + frame(0x89, b"?") + frame(0x80, b"lo")
        origin.sendall(b"HTTP/1.1 101 Switching Protocols\r\n" + UPGRADE
                       + b"Sec-WebSocket-Accept: " + accept + b"\r\n\r\n" + greeting)
        response = head(downstream)
        if bad:
            assert response[0].startswith(b"HTTP/1.1 502 "), "invalid upstream accept not rejected"
            return
        assert response[0].startswith(b"HTTP/1.1 101 ")
        verify_upgrade(response, [(b"sec-websocket-accept", ACCEPT)])
        assert downstream.read(len(greeting)) == greeting
        payload = bytes(range(120))
        request = (frame(0x8A, b"?", b"1234") + frame(0x01, b"ab", b"5678")
                   + frame(0x80, b"cd", b"abcd") + frame(0x82, payload, b"efgh")
                   + frame(0x89, b"ping", b"ijkl"))
        client.sendall(request)
        assert upstream.read(len(request)) == request
        reply = frame(0x8A, b"ping") + frame(0x82, payload) + frame(0x88, b"\x03\xe8")
        origin.sendall(reply)
        assert downstream.read(len(reply)) == reply
        close = frame(0x88, b"\x03\xe8", b"mnop")
        client.sendall(close)
        assert upstream.read(len(close)) == close


def offer(port):
    return (REQUEST + f"Host: {HOST}:{port}\r\n".encode() + UPGRADE
            + b"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: " + KEY + b"\r\n")


def qualify(proxy, root, listener):
    log = root / "proxy.log"
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "WINDIR") if k in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), TOKENFOLD_CONFIG_DIR=str(root),
               TOKENFOLD_DATA_DIR=str(root))
    command = [str(proxy), "--bind", f"{HOST}:0", "--upstream", f"http://{HOST}:{listener.getsockname()[1]}",
               "--websocket-relay", "--no-env-proxy", "--stateless", "--no-compress",
               "--upstream-timeout-secs", "3"]
    for conflict in (["--rpm", "1"], ["--response-timeout-secs", "2"],
                     ["--http-proxy", "http://127.0.0.1:1"]):
        rejected = subprocess.run(command + conflict, cwd=root, env=env, timeout=5,
                                  stdin=subprocess.DEVNULL, capture_output=True)
        assert rejected.returncode == 5 and b"--websocket-relay requires" in rejected.stderr, conflict
    with log.open("wb") as stderr, subprocess.Popen(
        command, cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=stderr,
    ) as child:
        try:
            deadline = time.monotonic() + 15
            while child.poll() is None and time.monotonic() < deadline:
                ready = re.search(rb"^tokenfold-proxy listening on 127\.0\.0\.1:(\d+) -> ", log.read_bytes(), re.M)
                if ready:
                    break
                time.sleep(0.05)
            else:
                raise AssertionError(f"proxy not ready (exit: {child.poll()})")
            port = int(ready[1])
            for bad in (False, True):
                with socket.create_connection((HOST, port), timeout=5) as client:
                    client.sendall(offer(port) + b"X-TokenFold-Fixture: private\r\nx-ToKeNfoLd-Other: private\r\n\r\n")
                    with listener.accept()[0] as origin:
                        origin.settimeout(5)
                        exchange(client, origin, bad)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                data = log.read_bytes()
                if data.endswith(b"\n") and b"-> 502 " in data and b"-> 101 " in data:
                    break
                time.sleep(0.05)
            assert sorted(re.findall(rb"^GET /v1/responses -> (\d+) ", data, re.M)) == [b"101", b"502"]
            assert b"private" not in data and KEY not in data
        finally:
            if child.poll() is None:
                child.kill()


def main():
    if not __debug__:
        raise SystemExit("qualification requires Python assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--proxy", type=Path)
    mode.add_argument("--self-test", action="store_true")
    args = parser.parse_args()
    if args.self_test:
        assert frame(0x81, b"Hello", bytes.fromhex("37fa213d")) == bytes.fromhex("818537fa213d7f9f4d5158")
        client, origin = socket.socketpair()
        with client, origin:
            client.settimeout(2)
            origin.settimeout(2)
            client.sendall(offer(1234) + b"\r\n")
            exchange(client, origin, False)
        print("WebSocket fixture self-test passed (no proxy)")
    else:
        with tempfile.TemporaryDirectory() as root, socket.create_server((HOST, 0)) as listener:
            listener.settimeout(5)
            qualify(args.proxy.resolve(strict=True), Path(root), listener)
        print("WebSocket loopback passed: duplex frames, header stripping, invalid accept rejection")


if __name__ == "__main__":
    main()
