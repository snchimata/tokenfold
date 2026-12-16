"""Check the Grafana template against the actual loopback proxy exposition."""

import argparse
import http.client
import json
import os
import re
import subprocess
import tempfile
import time
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
READY = re.compile(r"^tokenfold-proxy listening on 127\.0\.0\.1:([0-9]+) -> ", re.MULTILINE)
METRIC = re.compile(r"\btokenfold_[a-z0-9_]+\b")


def scrape(proxy):
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
    with tempfile.TemporaryDirectory() as scratch:
        env["TOKENFOLD_DATA_DIR"] = scratch
        env["TOKENFOLD_ANALYTICS_ENABLED"] = "false"
        config = Path(scratch) / "empty.toml"
        config.touch()  # Do not discover user config for this local fixture.
        stderr = Path(scratch) / "stderr.txt"
        with stderr.open("wb") as log, subprocess.Popen(
            [str(proxy), "--bind", "127.0.0.1:0", "--upstream", "http://127.0.0.1:1",
             "--insecure-upstream", "--no-env-proxy", "--stateless", "--config", str(config)],
            cwd=scratch, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=log,
        ) as child:
            try:
                deadline = time.monotonic() + 15
                while child.poll() is None and time.monotonic() < deadline:
                    if ready := READY.search(stderr.read_text(encoding="utf-8", errors="replace")):
                        try:
                            return read_metrics(int(ready[1]))
                        except ConnectionRefusedError:
                            pass  # The process announced the bind; wait for the listener.
                    time.sleep(0.05)
                diagnostic = stderr.read_text(encoding="utf-8", errors="replace")
                raise AssertionError(f"proxy did not serve its assigned loopback bind:\n{diagnostic}")
            finally:
                if child.poll() is None:
                    child.kill()


def read_metrics(port):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        client.request("GET", "/metrics")
        response = client.getresponse()
        assert response.status == 200, response.status
        assert response.getheader("Content-Type") == "text/plain; version=0.0.4"
        body = response.read(64 * 1024 + 1)
        assert len(body) <= 64 * 1024, "unexpectedly large metrics exposition"
        return body
    finally:
        client.close()


def check_dashboard(body):
    dashboard = json.loads((ROOT / "examples/grafana/tokenfold.json").read_text(encoding="utf-8"))
    names = {re.split(rb"[{ ]", line, maxsplit=1)[0].decode("ascii") for line in body.splitlines()
             if line and not line.startswith(b"#")}
    datasource, = dashboard["__inputs"]
    assert datasource["type"] == "datasource" and datasource["pluginId"] == "prometheus"
    source = {"type": "prometheus", "uid": "${" + datasource["name"] + "}"}
    assert dashboard["panels"], "empty dashboard"
    for panel in dashboard["panels"]:
        assert panel["datasource"] == source, panel["title"]
        assert panel["targets"], f'{panel["title"]}: no queries'
        for target in panel["targets"]:
            assert target["datasource"] == source, panel["title"]
            selected = set(METRIC.findall(target["expr"]))
            assert selected, f'{panel["title"]}: missing Tokenfold selector'
            assert not selected - names, f'{panel["title"]}: missing live series {selected - names}'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("proxy", type=Path, help="path to a built tokenfold-proxy")
    parser.add_argument("--promtool", type=Path, help="optional cached promtool binary")
    args = parser.parse_args()
    body = scrape(args.proxy.resolve(strict=True))
    if args.promtool:
        subprocess.run([str(args.promtool.resolve(strict=True)), "check", "metrics"], input=body, check=True, timeout=10)
    check_dashboard(body)
    print("Grafana metric selectors match live loopback Tokenfold /metrics")


if __name__ == "__main__":
    main()
