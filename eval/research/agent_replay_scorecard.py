#!/usr/bin/env python3
"""Capture and compare byte-level proxy replay on fixed public agent fixtures."""

import argparse
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
from queue import Empty, Full, Queue
import re
import socket
import subprocess
import sys
import tempfile
from contextlib import contextmanager, suppress
from threading import Thread
from time import perf_counter, sleep

from measure_proxy_compression_cap import find_port


FIXTURES = Path(__file__).resolve().parents[2] / "tests" / "fixtures" / "agent-replay"
CASES = {"claude": "/v1/messages", "codex": "/v1/responses"}
HOLDOUT_FIXTURES = Path(__file__).resolve().with_name("replay_holdouts")
HOLDOUT_CASES = {
    "claude-structured": CASES["claude"],
    "claude-logs": CASES["claude"],
    "codex-structured": CASES["codex"],
    "codex-search": CASES["codex"],
}
SUITES = ("recorded", "holdout")
MAX_BODY = 64 * 1024
MAX_REPORT = 16 * 1024
MAX_RESULT = 32 * 1024
TIMEOUT = 4
COUNTER_TIMEOUT = 8
ESTIMATOR = {"backend": "tiktoken", "model": "o200k_base", "is_exact": True}
REPLY = b'{"echo":true}'


def wire_json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def load_cases(suite="recorded"):
    if suite == "recorded":
        fixtures, routes = FIXTURES, CASES
    elif suite == "holdout":
        fixtures, routes = HOLDOUT_FIXTURES, HOLDOUT_CASES
    else:
        raise ValueError("unknown pinned replay suite")
    cases = []
    for case, route in routes.items():
        source = json.loads((fixtures / f"{case}.json").read_bytes())
        envelope = source["envelope"]
        static = wire_json(envelope)[:-1]
        history = envelope[source["history_key"]] = []
        turns = []
        for added in source["appended"]:
            history.extend(added)
            turns.append(wire_json(envelope))
        if source["route"] != route or not 2 <= len(turns) <= 8 or any(len(x) > MAX_BODY for x in turns):
            raise ValueError("unexpected pinned fixture shape")
        cases.append({"id": case, "route": route, "static": static, "turns": turns})
    return cases


def prefix_checks(static, previous, body):
    # Drop only the two known closing delimiters of the append-only fixture.
    return (
        body.startswith(static),
        body.startswith(previous) if previous is not None else None,
        body[:-2] if body.endswith(b"]}") else body,
    )


@contextmanager
def fake_upstream(port=0):
    captures = Queue(maxsize=2)

    class Upstream(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def setup(self):
            super().setup()
            self.connection.settimeout(TIMEOUT)

        def handle(self):
            # A client can reset its now-idle connection after reading the reply.
            with suppress(ConnectionResetError, BrokenPipeError):
                super().handle()

        def do_POST(self):
            lengths = self.headers.get_all("Content-Length") or []
            if (self.path not in CASES.values() or self.headers.get("Transfer-Encoding")
                or len(lengths) != 1 or not re.fullmatch(r"[0-9]{1,6}", lengths[0])
                or not 1 <= int(lengths[0]) <= MAX_BODY):
                self.send_error(400)
                return
            size = int(lengths[0])
            try:
                body = self.rfile.read(size)
                if len(body) != size:
                    self.close_connection = True
                    return
                captures.put_nowait((self.path, body))
            except (Full, TimeoutError):
                self.send_error(400)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(REPLY)))
            self.end_headers()
            self.wfile.write(REPLY)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", port), Upstream) as upstream:
        thread = Thread(target=upstream.serve_forever, daemon=True)
        thread.start()
        try:
            yield upstream.server_port, captures
        finally:
            upstream.shutdown()
            thread.join()


def require_loopback_only():
    if sys.platform != "linux" or {name for _, name in socket.if_nameindex()} != {"lo"}:
        raise ValueError("external capture requires a Linux loopback-only network namespace")


@contextmanager
def tokenfold_proxy(binary, upstream_port):
    with tempfile.TemporaryDirectory(prefix="tokenfold-agent-scorecard-") as cwd:
        config = Path(cwd) / "empty.toml"
        config.touch()
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
        env.update(TOKENFOLD_DATA_DIR=cwd, TOKENFOLD_ANALYTICS_ENABLED="false")
        command = [str(binary), "--bind", "127.0.0.1:0", "--upstream", f"http://127.0.0.1:{upstream_port}",
                   "--config", str(config), "--insecure-upstream", "--no-env-proxy", "--stateless"]
        with subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.PIPE, text=True) as proxy:
            try:
                ports = Queue()
                reader = Thread(target=find_port, args=(proxy.stderr, ports), daemon=True)
                reader.start()
                try:
                    yield ports.get(timeout=10)
                except Empty:
                    raise ValueError("managed proxy did not announce a loopback port") from None
            finally:
                if proxy.poll() is None:
                    proxy.kill()
                proxy.wait(timeout=5)
                reader.join(timeout=1)


def replay(port, captures, cases, counter_inputs=None):
    rows = []
    for case in cases:
        previous = None
        for turn, body in enumerate(case["turns"], 1):
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
            response_ok = False
            start = perf_counter()
            try:
                conn.request("POST", case["route"], body, {"Content-Type": "application/json",
                             "Authorization": "Bearer synthetic-local-" + case["id"]})
                response = conn.getresponse()
                response_ok = response.status == 200 and response.read(len(REPLY) + 1) == REPLY
            except (OSError, http.client.HTTPException):
                pass
            finally:
                conn.close()
            elapsed = round((perf_counter() - start) * 1000, 3)
            forwarded = []
            while not captures.empty():
                forwarded.append(captures.get_nowait())
            actual = forwarded[0][1] if len(forwarded) == 1 and forwarded[0][0] == case["route"] else None
            static = prior = None
            if actual is not None:
                static, prior, previous = prefix_checks(case["static"], previous, actual)
            else:
                previous = None
            if counter_inputs is not None:
                counter_inputs.append((body, actual))
            rows.append({"case": case["id"], "turn": turn, "route": case["route"],
                         "input_sha256": digest(body), "input_bytes": len(body),
                         "forwarded_sha256": digest(actual) if actual else None,
                         "forwarded_bytes": len(actual) if actual else None, "response_ok": response_ok,
                         "static_prefix_equal": static, "prior_prefix_equal": prior, "loopback_ms": elapsed})
    return rows


def pinned(value, digits):
    return isinstance(value, str) and re.fullmatch(rf"[a-f0-9]{{{digits}}}", value)


def pinned_artifact(path, expected):
    artifact = path.resolve(strict=True)
    if not artifact.is_file() or not pinned(expected, 64):
        raise ValueError("artifact must be a local file with a pinned SHA-256")
    with artifact.open("rb") as stream:
        sha = hashlib.sha256()
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            sha.update(chunk)
    if sha.hexdigest() != expected:
        raise ValueError("artifact does not match pinned SHA-256")
    return artifact


def exact_input_tokens(report, input_size):
    if isinstance(report, dict):
        receipt = report.get("receipt")
        count = report.get("tokens_before")
        if (isinstance(receipt, dict) and report.get("mode") == "observe"
            and report.get("kind") == "text" and report.get("exact") is True
            and receipt.get("format") == "plain_text" and receipt.get("estimator") == ESTIMATOR
            and receipt["estimator"]["is_exact"] is True
            and type(count) is int and 1 <= count <= input_size
            and type(receipt.get("original_tokens")) is int and receipt["original_tokens"] == count):
            return count
    raise ValueError("counter did not return an exact plain-text o200k_base input receipt")


def count_body(command, cwd, env, body):
    # Feed bytes unchanged; limit the child output while it is running.
    with subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as child:
        result = Queue(maxsize=1)

        def send():
            with suppress(BrokenPipeError), child.stdin:
                child.stdin.write(body)

        writer = Thread(target=send, daemon=True)
        reader = Thread(target=lambda: result.put(child.stdout.read(MAX_REPORT + 1)), daemon=True)
        writer.start()
        reader.start()
        try:
            output = result.get(timeout=COUNTER_TIMEOUT)
            if len(output) > MAX_REPORT or child.wait(timeout=1) != 0:
                raise ValueError("exact tokenizer CLI failed or exceeded its receipt limit")
        except (Empty, subprocess.TimeoutExpired):
            raise ValueError("exact tokenizer CLI timed out") from None
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            writer.join()
            reader.join()
    return exact_input_tokens(json.loads(output), len(body))


def add_token_counts(report, binary, sha256, bodies):
    with tempfile.TemporaryDirectory(prefix="tokenfold-scorecard-counter-") as cwd:
        config = Path(cwd) / "empty.toml"
        config.touch()
        env = {key: value for key, value in os.environ.items() if not key.upper().startswith("TOKENFOLD_")}
        command = [str(binary), "simulate", "--config", str(config), "--format", "text", "--model", "gpt-4o", "-"]
        counts = {}
        for row, (body, forwarded) in zip(report["rows"], bodies):
            for field, data in (("input_tokens", body), ("forwarded_tokens", forwarded)):
                if data is not None and data not in counts:
                    counts[data] = count_body(command, cwd, env, data)
                row[field] = counts.get(data)
    report["tokenizer"] = {"backend": ESTIMATOR["backend"], "encoding": ESTIMATOR["model"], "cli_sha256": sha256}


def make_report(implementation, revision, sha256, rows, setup):
    return {"schema": "tokenfold.agent-replay.v1", "implementation": implementation, "revision": revision,
            "artifact_sha256": sha256, "setup": setup, "rows": rows}


def managed_outputs(case, body):
    """Only tool JSON whitespace may change on these managed default fixtures."""
    yield body
    if case not in ("claude", "codex", "claude-structured", "codex-structured"):
        return
    request = json.loads(body)
    if case in ("claude", "claude-structured"):
        blocks = [block["content"][0] for message in request["messages"]
                  for block in message["content"] if block["type"] == "tool_result"]
        field = "text"
    else:
        blocks = [item for item in request["input"] if item["type"] == "function_call_output"]
        field = "output"
    # Two snapshots per fixture. Either one may be left untouched.
    if len(blocks) > 2:
        raise ValueError("unexpected holdout tool count")
    originals = [block[field] for block in blocks]
    compact = []
    for text in originals:
        if case == "codex":
            # Recorded Codex wraps the tool JSON inside a timed MCP text result.
            prefix, payload = text.split("Output:\n", 1)
            wrapper = json.loads(payload)
            item, = wrapper
            item["text"] = wire_json(json.loads(item["text"])).decode()
            compact.append(prefix + "Output:\n" + wire_json(wrapper).decode())
        else:
            compact.append(wire_json(json.loads(text)).decode())
    for mask in range(1, 1 << len(blocks)):
        for index, (block, text) in enumerate(zip(blocks, originals)):
            block[field] = compact[index] if mask & (1 << index) else text
        yield wire_json(request)


def validate_report(report, cases):
    fields = {"schema", "implementation", "revision", "artifact_sha256", "setup", "rows"}
    counted = isinstance(report, dict) and "tokenizer" in report
    if counted:
        fields.add("tokenizer")
        tokenizer = report["tokenizer"]
        if (not isinstance(tokenizer, dict) or tokenizer.keys() != {"backend", "encoding", "cli_sha256"}
            or tokenizer["backend"] != ESTIMATOR["backend"] or tokenizer["encoding"] != ESTIMATOR["model"]
            or not pinned(tokenizer["cli_sha256"], 64)):
            raise ValueError("invalid exact tokenizer provenance")
    if (not isinstance(report, dict) or report.keys() != fields or report["schema"] != "tokenfold.agent-replay.v1"
        or not isinstance(report["implementation"], str) or not re.fullmatch(r"[a-z0-9_-]{1,32}", report["implementation"])
        or not pinned(report["revision"], 40) or not pinned(report["artifact_sha256"], 64)
        or report["setup"] not in ("managed_tokenfold", "isolated_external")):
        raise ValueError("invalid capture provenance")
    expected = [((c["id"], turn, c["route"], digest(b), len(b)), b, c) for c in cases
                for turn, b in enumerate(c["turns"], 1)]
    rows = report["rows"]
    if not isinstance(rows, list) or len(rows) != len(expected):
        raise ValueError("capture does not match pinned fixture rows")
    input_fields = ("case", "turn", "route", "input_sha256", "input_bytes")
    output_fields = {"forwarded_sha256", "forwarded_bytes", "response_ok", "static_prefix_equal",
                     "prior_prefix_equal", "loopback_ms"}
    if counted:
        output_fields.update(("input_tokens", "forwarded_tokens"))
    previous = None
    for row, (pin, body, case) in zip(rows, expected):
        if (not isinstance(row, dict) or row.keys() != set(input_fields) | output_fields
            or type(row["turn"]) is not int or type(row["input_bytes"]) is not int
            or tuple(row[k] for k in input_fields) != pin):
            raise ValueError("capture does not match pinned fixture rows")
        size, sha = row["forwarded_bytes"], row["forwarded_sha256"]
        timing = row["loopback_ms"]
        if (type(row["response_ok"]) is not bool or type(timing) not in (int, float)
            or not 0 <= timing <= 60_000 or not math.isfinite(timing)
            or any(type(row[k]) not in (bool, type(None)) for k in ("static_prefix_equal", "prior_prefix_equal"))
            or (row["turn"] == 1 and row["prior_prefix_equal"] is not None)
            or (size is None and (sha is not None or row["static_prefix_equal"] is not None
                                  or row["prior_prefix_equal"] is not None))
            or (size is not None and (type(size) is not int or not 1 <= size <= MAX_BODY or not pinned(sha, 64)
                                      or type(row["static_prefix_equal"]) is not bool))):
            raise ValueError("invalid capture measurement")
        if row["turn"] == 1 or size is None:
            previous = None
        if (size is not None and report["setup"] == "managed_tokenfold"
            and (row["case"] in CASES or row["case"] in HOLDOUT_CASES)):
            actual = next((wire for wire in managed_outputs(row["case"], body)
                           if len(wire) == size and digest(wire) == sha), None)
            if actual is None:
                suite = "recorded" if row["case"] in CASES else "holdout"
                raise ValueError(f"managed {suite} changed protected bytes or tool values")
            static, prior, previous = prefix_checks(case["static"], previous, actual)
            if row["static_prefix_equal"] is not static or row["prior_prefix_equal"] is not prior:
                raise ValueError("managed prefix evidence disagrees with forwarded bytes")
        if counted:
            a, b = row["input_tokens"], row["forwarded_tokens"]
            if (type(a) is not int or not 1 <= a <= row["input_bytes"]
                or (size is None and b is not None)
                or (size is not None and (type(b) is not int or not 1 <= b <= size))
                or (row["input_sha256"] == sha and a != b)):
                raise ValueError("invalid exact token counts")


def compare(left, right, cases):
    validate_report(left, cases)
    validate_report(right, cases)
    tokenizer = left.get("tokenizer")
    matched = tokenizer is not None and tokenizer == right.get("tokenizer")
    if matched:
        counts = {}
        for arm in (left, right):
            for row in arm["rows"]:
                for side in ("input", "forwarded"):
                    sha, n = row[f"{side}_sha256"], row[f"{side}_tokens"]
                    if sha is not None and counts.setdefault(sha, n) != n:
                        raise ValueError("inconsistent exact counts for identical bytes")
    failed = {row["case"] for arm in (left, right) for row in arm["rows"]
              if row["forwarded_bytes"] is None or not row["response_ok"] or not row["static_prefix_equal"]
              or (row["turn"] > 1 and row["prior_prefix_equal"] is not True)}
    rows = []
    for a, b in zip(left["rows"], right["rows"]):
        comparable = a["case"] not in failed
        rows.append({"case": a["case"], "turn": a["turn"], "left": a, "right": b, "comparable": comparable,
                     "forwarded_byte_delta": a["forwarded_bytes"] - b["forwarded_bytes"] if comparable else None,
                     "forwarded_token_delta": (a["forwarded_tokens"] - b["forwarded_tokens"]
                                               if comparable and matched else None)})
    return {"schema": "tokenfold.agent-replay-comparison.v1",
            "left": {k: v for k, v in left.items() if k != "rows"},
            "right": {k: v for k, v in right.items() if k != "rows"},
            "rows": rows, "token_counts": tokenizer if matched else None, "provider_cache_hits": None, "model_quality": None}


def wire_by_agent(comparison):
    """Full request bodies, including tool injection. Not a cache or quality estimate."""
    result = {}
    for agent, route in CASES.items():
        pairs = [p for p in comparison["rows"] if p["left"]["route"] == route]
        complete = bool(pairs) and all(p[arm]["response_ok"] and p[arm]["forwarded_bytes"] is not None
                                       for p in pairs for arm in ("left", "right"))
        item = {"requests": len(pairs), "transport_ok": complete,
                "prefix_comparable": complete and all(p["comparable"] for p in pairs)}
        for unit in ("bytes", "tokens"):
            if not complete or (unit == "tokens" and comparison["token_counts"] is None):
                item[unit] = None
                continue
            left, right = (sum(p[arm]["forwarded_" + unit] for p in pairs) for arm in ("left", "right"))
            item[unit] = {"input": sum(p["left"]["input_" + unit] for p in pairs),
                          "left": left, "right": right, "delta": left - right}
        item["token_target"] = None
        if item["prefix_comparable"] and item["tokens"] is not None:
            # Validated reports follow the pinned order, so the last row is the final turn.
            cases = {}
            for pair in pairs:
                case = cases.setdefault(pair["case"], {"delta": 0})
                case["delta"] += pair["forwarded_token_delta"]
                case["final_delta"] = pair["forwarded_token_delta"]
            wins = sum(case["delta"] < 0 for case in cases.values())
            final = sum(case["final_delta"] for case in cases.values())
            item["token_target"] = {
                "cases": cases, "wins": wins, "final_delta": final,
                "left_wins": item["tokens"]["delta"] < 0 and final < 0 and 2 * wins > len(cases),
            }
        result[agent] = item
    return result


def read_report(path):
    def unique(pairs):
        obj = dict(pairs)
        if len(obj) != len(pairs):
            raise ValueError("duplicate report field")
        return obj

    with path.open("rb") as stream:
        body = stream.read(MAX_REPORT + 1)
    if len(body) > MAX_REPORT:
        raise ValueError("capture report exceeds size limit")
    return json.loads(body, object_pairs_hook=unique)


def wait_readyz(port):
    deadline = perf_counter() + 30
    while (remaining := deadline - perf_counter()) > 0:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=min(1, remaining))
        try:
            conn.request("GET", "/readyz")
            if conn.getresponse().status == 200:
                return
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
        sleep(min(0.1, remaining))
    raise ValueError("external proxy did not become ready on /readyz within 30 seconds")


def capture(args, cases):
    if not pinned(args.revision, 40) or not pinned(args.sha256, 64):
        raise ValueError("capture requires a full lowercase revision and SHA-256")
    artifact = pinned_artifact(args.artifact, args.sha256)
    if (args.tokenizer_cli is None) != (args.tokenizer_sha256 is None):
        raise ValueError("provide both the tokenizer CLI and its pinned SHA-256")
    counter_inputs = [] if args.tokenizer_cli else None
    counter = pinned_artifact(args.tokenizer_cli, args.tokenizer_sha256) if args.tokenizer_cli else None
    if not re.fullmatch(r"[a-z0-9_-]{1,32}", args.implementation):
        raise ValueError("implementation must be a short ASCII label")
    external = args.proxy_port is not None
    if external:
        require_loopback_only()
        if (args.upstream_port is None or not 1024 <= args.proxy_port <= 65535
            or not 1024 <= args.upstream_port <= 65535 or args.proxy_port == args.upstream_port):
            raise ValueError("external capture requires distinct proxy and upstream ports in [1024,65535]")
    elif args.wait_readyz:
        raise ValueError("--wait-readyz requires external capture ports")
    elif args.implementation != "tokenfold" or args.upstream_port is not None:
        raise ValueError("only the Tokenfold launch is managed; use isolated external capture otherwise")
    with fake_upstream(args.upstream_port or 0) as (upstream, captures):
        if external:
            if args.wait_readyz:
                wait_readyz(args.proxy_port)
            rows = replay(args.proxy_port, captures, cases, counter_inputs)
        else:
            with tokenfold_proxy(artifact, upstream) as port:
                rows = replay(port, captures, cases, counter_inputs)
    setup = "isolated_external" if external else "managed_tokenfold"
    report = make_report(args.implementation, args.revision, args.sha256, rows, setup)
    if counter is not None:
        add_token_counts(report, counter, args.tokenizer_sha256, counter_inputs)
    validate_report(report, cases)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    record = commands.add_parser("capture")
    record.add_argument("--implementation", required=True)
    record.add_argument("--artifact", required=True, type=Path)
    record.add_argument("--revision", required=True)
    record.add_argument("--sha256", required=True)
    record.add_argument("--proxy-port", type=int)
    record.add_argument("--upstream-port", type=int)
    record.add_argument("--wait-readyz", action="store_true",
                        help="wait for external /readyz after the fake upstream listens")
    record.add_argument("--tokenizer-cli", type=Path, help="local Tokenfold CLI with exact o200k_base receipt")
    record.add_argument("--tokenizer-sha256", help="require this exact CLI binary SHA-256")
    cmp = commands.add_parser("compare")
    cmp.add_argument("--wire", action="store_true",
                     help="also total complete requests by agent, independent of prefix equality")
    cmp.add_argument("left", type=Path)
    cmp.add_argument("right", type=Path)
    for command in (record, cmp):
        command.add_argument("--suite", choices=SUITES, default="recorded", help="pinned replay fixture suite")
    args = parser.parse_args()
    try:
        cases = load_cases(args.suite)
        report = (capture(args, cases) if args.mode == "capture"
                  else compare(read_report(args.left), read_report(args.right), cases))
        if args.mode == "compare" and args.wire:
            report["wire_by_agent"] = wire_by_agent(report)
        encoded = json.dumps(report, indent=2, allow_nan=False)
        limit = MAX_REPORT if args.mode == "capture" else MAX_RESULT
        if len(encoded) + 1 > limit:
            raise ValueError("result exceeds size limit")
        print(encoded)
    except (OSError, ValueError, RecursionError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
