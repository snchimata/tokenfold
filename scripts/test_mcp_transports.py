"""Compare the same MCP session over CLI stdio and authenticated loopback HTTP."""

import argparse
import http.client
import json
import os
import re
import secrets
import subprocess
import tempfile
import time
from pathlib import Path


VERSION = "2025-11-25"
READY = re.compile(rb"^tokenfold-proxy listening on 127\.0\.0\.1:(\d+) -> ", re.MULTILINE)
GOLDENS = Path(__file__).resolve().parents[1] / "tests/fixtures/sdk-prepare/lossless.json"


def session(fixtures):
    def call(key, tool, arguments):
        return {"jsonrpc": "2.0", "id": key, "method": "tools/call",
                "params": {"name": f"tokenfold_{tool}", "arguments": arguments}}

    yield {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": VERSION, "capabilities": {},
        "clientInfo": {"name": "parity", "version": "1.0"}}}
    yield {"jsonrpc": "2.0", "method": "notifications/initialized"}
    yield {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}
    yield call("detect", "detect", {"content": "fn main() {}"})
    for fixture in fixtures:
        request = fixture["call"]
        data = request["input"]
        text = data["text"] if "text" in data else json.dumps(data["value"], separators=(",", ":"))
        arguments = {"content": text, "format": "json", "fidelity": "lossless",
                     **request.get("options", {})}
        yield call(fixture["name"], "compress", arguments)
        yield call("inspect:" + fixture["name"], "inspect", arguments)
    yield call("bad-input", "compress", {})
    yield call("missing", "retrieve", {"hash": "0" * 64})
    yield call("stats", "stats", {})


def post(port, token, request):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
    try:
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "Origin": f"http://127.0.0.1:{port}", "X-TokenFold-Proxy-Token": token}
        if request["method"] != "initialize":
            headers["MCP-Protocol-Version"] = VERSION
        client.request("POST", "/mcp", json.dumps(request), headers)
        response = client.getresponse()
        body = response.read(1024 * 1024)
        if "id" not in request:
            assert response.status == 202 and not body, response.status
            return None
        assert response.status == 200, (request["id"], response.status)
        assert response.headers.get_content_type() == "application/json"
        return json.loads(body)
    finally:
        client.close()


def http_replies(proxy, env, root, requests):
    token = secrets.token_hex(32)
    refused = subprocess.run(
        [str(proxy), "--bind", "127.0.0.1:0", "--upstream", "http://127.0.0.1:1",
         "--insecure-upstream", "--no-env-proxy", "--mcp-http"],
        cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=10,
    )
    assert refused.returncode == 5 and b"--mcp-http requires" in refused.stderr
    stderr = root / "proxy.log"
    with stderr.open("wb") as log, subprocess.Popen(
        [str(proxy), "--bind", "127.0.0.1:0", "--upstream", "http://127.0.0.1:1",
         "--insecure-upstream", "--no-env-proxy", "--mcp-http"],
        cwd=root, env=dict(env, TOKENFOLD_PROXY_TOKEN=token),
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log,
    ) as child:
        try:
            deadline = time.monotonic() + 15
            while child.poll() is None and time.monotonic() < deadline:
                ready = READY.search(stderr.read_bytes())
                if ready:
                    port = int(ready[1])
                    return [post(port, token, request) for request in requests]
                time.sleep(0.05)
            raise AssertionError(f"no loopback listener (proxy exit: {child.poll()})")
        finally:
            if child.poll() is None:
                child.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("proxy", type=Path)
    args = parser.parse_args()
    fixtures = json.loads(GOLDENS.read_text(encoding="utf-8"))
    requests = list(session(fixtures))
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch).resolve()
        env = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "WINDIR") if key in os.environ}
        env.update(HOME=scratch, USERPROFILE=scratch, TOKENFOLD_CONFIG_DIR=str(root),
                   TOKENFOLD_DATA_DIR=str(root), TOKENFOLD_ANALYTICS_ENABLED="false",
                   TOKENFOLD_RETRIEVAL_BACKEND="memory")
        stdio = subprocess.run(
            [str(args.cli.resolve(strict=True)), "mcp", "serve"], cwd=root, env=env,
            input=b"".join(json.dumps(item).encode() + b"\n" for item in requests),
            stdout=subprocess.PIPE, check=True, timeout=30,
        )
        replies = [json.loads(line) for line in stdio.stdout.splitlines()]
        http_results = http_replies(args.proxy.resolve(strict=True), env, root, requests)

    expected_ids = [request["id"] for request in requests if "id" in request]
    assert [reply["id"] for reply in replies] == expected_ids
    responses = [reply for reply in http_results if reply is not None]
    assert [reply["id"] for reply in responses] == expected_ids
    for expected, actual in zip(replies, responses):
        assert expected == actual, f"MCP transports differ at id={expected['id']}"
    results = {reply["id"]: reply["result"] for reply in replies}
    assert results[1]["protocolVersion"] == VERSION
    assert "tokenfold_read" not in {tool["name"] for tool in results[2]["tools"]}
    assert results["detect"]["isError"] is False
    for fixture in fixtures:
        key = fixture["name"]
        assert results[key]["structuredContent"]["content"] == fixture["expected"]["output"], key
        assert set(results["inspect:" + key]["structuredContent"]) == {"report"}
    assert results["bad-input"]["isError"] is True
    assert results["missing"]["structuredContent"]["status"] == "missing"
    assert results["stats"]["structuredContent"]["retrieval"]["misses"] == 1
    print(f"MCP: {len(replies)} identical replies and one accepted notification")


if __name__ == "__main__":
    main()
