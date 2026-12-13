"""Disposable hosted-runner LaunchAgent probe. Not a product ownership API."""
import errno
import hashlib
import http.client
import json
import socket
import os
from pathlib import Path
import platform
import plistlib
import re
import secrets
import select
import subprocess
import sys
import tempfile
import time


class ProbeError(RuntimeError):
    pass


def require(condition, reason):
    if not condition:
        raise ProbeError(reason)


def sanitize(raw: str, label: str, path: str, generation: str, uid: int,
             arguments=None, expected_pid=None) -> dict:
    """Match only the deterministic test job; never return raw launchctl fields."""
    domain = f"gui/{uid}"
    lines = raw.splitlines()
    require(lines and lines[0] == f"{domain}/{label} = {{" and lines[-1] == "}", "target")
    fields = {}
    block = None
    for line in lines[1:-1]:
        if block is not None:
            if line == "\t}":
                block = None
            else:
                require(line.startswith("\t\t"), "nested syntax")
                fields[block].append(line[2:])
        elif line:
            require(line.startswith("\t") and not line.startswith("\t\t"), "job syntax")
            key, sep, value = line[1:].partition(" = ")
            require(sep and key and key not in fields, "duplicate or malformed field")
            if value == "{":
                block = key
                fields[key] = []
            else:
                fields[key] = value
    require(block is None, "unclosed block")
    arguments = arguments or ["/bin/sleep", "60"]
    for key, expected in (("path", path), ("type", "LaunchAgent"), ("program", arguments[0]),
                          ("arguments", arguments)):
        require(fields.get(key) == expected, key)
    require(re.fullmatch(rf"{domain} \[[0-9]+\]", str(fields.get("domain"))), "domain")
    environment = fields.get("environment")
    require(isinstance(environment, list), "environment")
    markers = [item for item in environment if item.startswith("TOKENFOLD_FIXTURE_ID ")]
    require(markers == [f"TOKENFOLD_FIXTURE_ID => {generation}"], "generation")
    state = fields.get("state")
    require(state in ("running", "not running"), "state")
    if state == "running":
        require(re.fullmatch(r"[1-9][0-9]*", str(fields.get("pid"))), "pid")
    else:
        require("pid" not in fields, "unexpected pid")
    if expected_pid is not None:
        require(fields.get("pid") == str(expected_pid), "health pid")
    return dict(target=True, path=True, program=True, arguments=True, generation=True,
                domain=True, state=state, pid_present="pid" in fields)


def absent(code, output, label, uid):
    message = f'Could not find service "{label}" in domain for user gui: {uid}'
    return code == 113 and output.splitlines() in ([message], ["Bad request.", message])


def launchctl(*args):
    # Job output can include private environment values. Keep it in bounded memory.
    with subprocess.Popen(["/bin/launchctl", *args], stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          env={"LC_ALL": "C", "PATH": "/usr/bin:/bin"}) as proc:
        try:
            deadline = time.monotonic() + 4
            output = bytearray()
            while True:
                left = deadline - time.monotonic()
                require(left > 0 and select.select([proc.stdout], [], [], left)[0], "timeout")
                chunk = os.read(proc.stdout.fileno(), 8192)
                if not chunk:
                    break
                output.extend(chunk)
                require(len(output) <= 262144, "output size")
            return proc.wait(timeout=max(0, deadline - time.monotonic())), output.decode()
        finally:
            if proc.poll() is None:
                proc.kill()  # Only the direct launchctl child, never a service PID.


def console_owner():
    return os.stat("/dev/console").st_uid


def probe(report):
    require(sys.platform == "darwin" and sys.flags.isolated
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.getenv("GITHUB_ACTIONS") == "true"
            and os.getenv("TOKENFOLD_LAUNCHD_FIXTURE") == "1", "runner guard")
    uid = os.getuid()
    require(uid == os.geteuid() == console_owner() and uid > 0, "GUI owner")
    with open("/System/Library/CoreServices/SystemVersion.plist", "rb") as version:
        report.update(architecture=platform.machine(), os_version=platform.mac_ver()[0],
                      os_build=plistlib.load(version)["ProductBuildVersion"])
    if os.getenv("TOKENFOLD_LAUNCHD_PROXY") == "1":
        # Preserve an ambiguous loaded job and its files until the disposable runner is discarded.
        root = Path(tempfile.mkdtemp(prefix="launchd-proxy-")).resolve(strict=True)
        recovery(report, uid, launchctl, Path("target/release/tokenfold-proxy").resolve(strict=True), root)
    else:
        exercise(report, uid, launchctl)


def healthy_pid(port, deadline, previous=None):
    while time.monotonic() < deadline:
        client = http.client.HTTPConnection("127.0.0.1", port, timeout=0.5)
        try:
            client.request("GET", "/health")
            response = client.getresponse()
            require(response.status == 200, "health status")
            data = json.loads(response.read(16384))
            pid = data.get("pid")
            require(data.get("status") == "ok" and data.get("service") == "tokenfold-proxy"
                    and type(pid) is int and pid > 0, "health identity")
            if pid != previous:
                return pid
        except (ConnectionError, TimeoutError):
            pass
        finally:
            client.close()
        time.sleep(0.1)
    raise ProbeError("health timeout")


def listener_closed(port):
    with socket.socket() as listener:
        listener.settimeout(0.5)
        return listener.connect_ex(("127.0.0.1", port)) == errno.ECONNREFUSED


def recovery(report, uid, manager, proxy, root):
    domain = f"gui/{uid}"
    label = "local.disposable.proxy-fixture." + secrets.token_hex(16)
    target = domain + "/" + label
    generation = secrets.token_hex(16)
    path = root / "proxy.plist"
    config = root / "config.toml"
    config.write_bytes(b"")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    args = [str(proxy), "--config", str(config), "--bind", f"127.0.0.1:{port}",
            "--stateless", "--retrieval-backend", "memory", "--no-env-proxy",
            "--upstream", "http://127.0.0.1:1"]
    body = plistlib.dumps(dict(Label=label, Program=args[0], ProgramArguments=args,
                               RunAtLoad=True, KeepAlive={"SuccessfulExit": False},
                               ThrottleInterval=2, EnvironmentVariables={
                                   "TOKENFOLD_FIXTURE_ID": generation,
                                   "TOKENFOLD_ANALYTICS_ENABLED": "false",
                                   "TOKENFOLD_DATA_DIR": str(root / "data")}))
    path.write_bytes(body)
    inode = path.stat().st_ino
    digest = hashlib.sha256(proxy.read_bytes()).hexdigest()
    report["proxy_sha256"] = digest

    def verify(pid=None):
        require(console_owner() == uid, "console owner")
        require(path.lstat().st_ino == inode and path.read_bytes() == body, "plist identity")
        require(hashlib.sha256(proxy.read_bytes()).hexdigest() == digest, "proxy identity")
        code, raw = manager("print-disabled", domain)
        require(code == 0 and label not in raw and "disabled services = {" in raw, "override")
        code, raw = manager("print", target)
        if pid is None:
            require(absent(code, raw, label, uid), "expected absence")
        else:
            require(code == 0, "loaded job")
            sanitize(raw, label, str(path), generation, uid, args, pid)

    report["stage"] = "proxy bootstrap"
    verify()
    require(manager("bootstrap", domain, str(path))[0] == 0, "proxy bootstrap")
    first = healthy_pid(port, time.monotonic() + 10)
    verify(first)
    report["stage"] = "proxy recovery"
    started = time.monotonic()
    require(manager("kill", "SIGKILL", target)[0] == 0, "proxy signal")
    second = healthy_pid(port, started + 10, first)
    verify(second)
    elapsed = time.monotonic() - started
    report["recovery_ms"] = round(elapsed * 1000, 2)
    report["stage"] = "proxy bootout"
    require(manager("bootout", domain, str(path))[0] == 0, "proxy bootout")
    deadline = time.monotonic() + 4
    while True:
        code, raw = manager("print", target)
        if absent(code, raw, label, uid) and listener_closed(port):
            break
        require(time.monotonic() < deadline, "proxy bootout incomplete")
        if code == 0:
            sanitize(raw, label, str(path), generation, uid, args)
        else:
            require(absent(code, raw, label, uid), "proxy bootout identity")
        time.sleep(0.1)
    verify()
    path.unlink()
    config.unlink()
    require(elapsed < 10, "late recovery")
    require(not path.exists(), "plist cleanup")
    report["stage"] = "complete"


def exercise(report, uid, manager):
    domain = f"gui/{uid}"
    label = "local.disposable.launchd-fixture." + secrets.token_hex(16)
    target = domain + "/" + label
    generation = secrets.token_hex(16)
    definition = {"Label": label, "Program": "/bin/sleep", "ProgramArguments": ["/bin/sleep", "60"],
                  "RunAtLoad": False, "EnvironmentVariables": {"TOKENFOLD_FIXTURE_ID": generation}}

    def call(stage, *args):
        report["stage"] = stage
        code, raw = manager(*args)
        report[stage + "_exit"] = code
        return code, raw

    def check_domain():
        code, raw = call("disabled_check", "print-disabled", domain)
        require(code == 0 and label not in raw and "disabled services = {" in raw, "override")

    check_domain()
    with tempfile.TemporaryDirectory(prefix="launchd-fixture-") as temp:
        directory = Path(temp).resolve(strict=True)
        path = directory / "primary.plist"
        other = directory / "other.plist"
        body = plistlib.dumps(definition)
        path.write_bytes(body)
        inode = path.stat()
        changed = dict(definition, EnvironmentVariables={"TOKENFOLD_FIXTURE_ID": secrets.token_hex(16)},
                       ProgramArguments=["/bin/sleep", "59"])
        other.write_bytes(plistlib.dumps(changed))

        def inspect(stage):
            code, raw = call(stage, "print", target)
            require(code == 0, "inspect exit")
            report[stage] = sanitize(raw, label, str(path), generation, uid)
            return raw

        def verify_identity(stage):
            check_domain()
            require(path.lstat().st_ino == inode.st_ino and path.read_bytes() == body, "plist identity")
            inspect(stage)

        code, raw = call("before", "print", target)
        require(absent(code, raw, label, uid), "unrecognized absence")
        report["absence_prefix"] = raw.startswith("Bad request.\n")
        code, _ = call("bootstrap", "bootstrap", domain, str(path))
        require(code == 0, "bootstrap")
        try:
            inspect("idle")
            require(report["idle"]["state"] == "not running", "idle")
            code, _ = call("conflict", "bootstrap", domain, str(other))
            require(code > 0, "bootstrap conflict")
            raw = inspect("after_conflict")
            # Match proposed foreign path and stale definitions against the actual cached job.
            for field, expected_path, expected_definition in (
                ("path", other, definition), ("generation", path, dict(
                    definition, EnvironmentVariables=changed["EnvironmentVariables"])),
                ("arguments", path, dict(definition, ProgramArguments=changed["ProgramArguments"])),
            ):
                try:
                    sanitize(raw, label, str(expected_path),
                             expected_definition["EnvironmentVariables"]["TOKENFOLD_FIXTURE_ID"], uid,
                             expected_definition["ProgramArguments"])
                except ProbeError as error:
                    require(str(error) == field, "identity check")
                    report[field + "_mismatch_refused"] = True
                else:
                    raise ProbeError("unrecognized identity mismatch")
            verify_identity("before_start")
            require(report["before_start"]["state"] == "not running", "unexpected start")
            code, _ = call("start", "kickstart", target)
            require(code == 0, "kickstart")
            deadline = time.monotonic() + 4
            while True:
                try:
                    inspect("started")
                except ProbeError as error:
                    # kickstart can return before launchd reports a stable state.
                    if str(error) != "state":
                        raise
                else:
                    if report["started"]["state"] == "running":
                        break
                require(time.monotonic() < deadline, "running")
                time.sleep(0.1)
        finally:
            # Never use just the label to unload a job, even during failure cleanup.
            verify_identity("before_bootout")
            code, _ = call("bootout", "bootout", domain, str(path))
            require(code == 0, "bootout")
            deadline = time.monotonic() + 4
            while True:
                code, raw = call("after", "print", target)
                if absent(code, raw, label, uid):
                    break
                require(code == 0 and time.monotonic() < deadline, "bootout incomplete")
                sanitize(raw, label, str(path), generation, uid)
                time.sleep(0.1)
    report["stage"] = "complete"


if __name__ == "__main__":
    report = {"ok": False, "stage": "preflight"}
    try:
        probe(report)
        report["ok"] = True
    except ProbeError as error:
        report["failure"] = str(error)
    except Exception as error:
        report["failure"] = type(error).__name__
    print(json.dumps(report, separators=(",", ":")))
    sys.exit(0 if report["ok"] else 1)
