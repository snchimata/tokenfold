"""Hosted-only product probe. Run with python3 -I after building both release binaries."""
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time


LABEL = "io.github.snchimata.tokenfold"
PORT = 8787


def probe(report):
    if not (sys.platform == "darwin" and sys.flags.isolated
            and os.getenv("TOKENFOLD_MACOS_PRODUCT_TEST") == "1"
            and os.getenv("RUNNER_ENVIRONMENT") == "github-hosted"
            and os.getenv("GITHUB_EVENT_NAME") == "pull_request"
            and os.getenv("GITHUB_ACTIONS") == "true" and os.getenv("RUNNER_OS") == "macOS"):
        raise SystemExit("refused: isolated GitHub-hosted macOS product probe only")

    import pwd
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    from launchd_fixture import absent, console_owner, healthy_pid, launchctl, listener_closed, require, sanitize

    uid = os.getuid()
    report.update(architecture=platform.machine(), os_version=platform.mac_ver()[0])
    require(uid > 0 and uid == os.geteuid() == console_owner() and os.getgid() == os.getegid(), "owner")
    home = Path(pwd.getpwuid(uid).pw_dir)
    require(home.parent == Path("/Users") and home == Path.home() == home.resolve(strict=True), "home")
    for directory in (home, home / "Library"):
        meta = directory.lstat()
        require(stat.S_ISDIR(meta.st_mode) and meta.st_uid == uid and not meta.st_mode & 0o022, "home")
    path = home / "Library/LaunchAgents" / (LABEL + ".plist")
    domain = f"gui/{uid}"
    target = f"{domain}/{LABEL}"

    def unloaded():
        require(absent(*launchctl("print", target), LABEL, uid) and listener_closed(PORT), "not absent")

    def fresh():
        require(not os.path.lexists(path), "existing plist")
        unloaded()
        code, output = launchctl("print-disabled", domain)
        require(code == 0 and "disabled services = {" in output and LABEL not in output, "override")

    report["stage"] = "preflight"
    fresh()
    # Never recursively remove a tree that might still back a loaded or ambiguous job.
    root = Path(tempfile.mkdtemp(prefix=".tokenfold-product-", dir=home))
    original = root.lstat()
    cli, proxy, config = (root / name for name in ("tokenfold", "tokenfold-proxy", "config.toml"))
    for binary in (cli, proxy):
        shutil.copyfile(Path("target/release") / binary.name, binary)
        binary.chmod(0o700)
    config.write_text('[proxy]\nupstream="http://127.0.0.1:1"\nstateless=true\n'
                      'no_env_proxy=true\n[analytics]\nenabled=false\n', encoding="ascii")
    config.chmod(0o600)
    args = [str(proxy), "--config", str(config), "--bind", f"127.0.0.1:{PORT}"]
    paths = ["--proxy", proxy, "--config", config]

    def snapshot(file):
        with open(file, "rb", opener=lambda name, flags: os.open(
                name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)) as stream:
            meta = os.fstat(stream.fileno())
            require(stat.S_ISREG(meta.st_mode) and meta.st_uid == uid and meta.st_nlink == 1
                    and stat.S_IMODE(meta.st_mode) == (0o700 if file in (cli, proxy) else 0o600)
                    and os.path.samestat(meta, file.lstat()), "file")
            if file == path:
                value = stream.read(16385)
                require(len(value) <= 16384, "plist")
            else:
                value = hashlib.file_digest(stream, "sha256").hexdigest()
            return meta.st_dev, meta.st_ino, value

    pins = {file: snapshot(file) for file in (cli, proxy, config)}
    report.update(cli_sha256=pins[cli][2], proxy_sha256=pins[proxy][2])

    def check():
        meta = root.lstat()
        require(console_owner() == uid and os.path.samestat(original, meta)
                and stat.S_ISDIR(meta.st_mode) and meta.st_uid == uid
                and stat.S_IMODE(meta.st_mode) == 0o700 and root.resolve(strict=True) == root
                and all(snapshot(file) == pin for file, pin in pins.items()), "identity")

    def service(action, *options):
        check()
        result = subprocess.run([cli, "service", action, *options], cwd=root, timeout=22,
                                stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, env={"PATH": "/usr/bin:/bin", "HOME": str(home),
                                                             "TOKENFOLD_ANALYTICS_ENABLED": "false"})
        require(result.returncode == 0, action)
        return result.stdout

    def status(state):
        require(json.loads(service("status", "--json")) ==
                {"state": state, "enabled": state != "not_installed"}, "status")

    report["stage"] = "install"
    status("not_installed")
    fresh()
    service("install", *paths)
    pin = snapshot(path)
    definition = plistlib.loads(pin[2])
    generation = definition["EnvironmentVariables"]["TOKENFOLD_SERVICE_ID"]
    require(re.fullmatch("[a-f0-9]{32}", generation) and definition == dict(
        Label=LABEL, Program=str(proxy), ProgramArguments=args, RunAtLoad=True,
        KeepAlive={"SuccessfulExit": False}, ThrottleInterval=2,
        EnvironmentVariables={"TOKENFOLD_SERVICE_ID": generation}), "definition")
    pins[path] = pin

    def running(previous=None, deadline=None):
        pid = healthy_pid(PORT, deadline or time.monotonic() + 10, previous)
        status("active")
        code, raw = launchctl("print", target)
        # The disposable parser uses a different marker name. Reject any ambiguity.
        require(code == 0 and "TOKENFOLD_FIXTURE_ID" not in raw
                and raw.count("TOKENFOLD_SERVICE_ID") == 1, "marker")
        sanitize(raw.replace("TOKENFOLD_SERVICE_ID", "TOKENFOLD_FIXTURE_ID"),
                 LABEL, str(path), generation, uid, args, pid)
        return pid

    try:
        report["stage"] = "start"
        status("not_loaded")
        unloaded()
        service("start")
        first = running()
        report["stage"] = "ensure"
        service("ensure", *paths, "--installed-only")
        require(running() == first, "changed pid")
        report["ensure_pid_unchanged"] = True
        report["stage"] = "restart"
        started = time.monotonic()
        service("restart")
        second = running(first, started + 10)
        elapsed = time.monotonic() - started
        require(elapsed < 10, "restart")
        report["restart_ms"] = round(elapsed * 1000, 2)
        report["stage"] = "recovery"
        started = time.monotonic()
        require(launchctl("kill", "SIGKILL", target)[0] == 0, "signal")
        running(second, started + 10)
        elapsed = time.monotonic() - started
        require(elapsed < 10, "recovery")
        report["recovery_ms"] = round(elapsed * 1000, 2)
        report["stage"] = "stop"
        service("stop")
        status("not_loaded")
        unloaded()
    finally:
        # Product commands independently verify the exact on-disk and loaded generation.
        report["cleanup"] = False
        service("uninstall")
        del pins[path]
        status("not_installed")
        fresh()
        check()
        for file in pins:
            file.unlink()
        root.rmdir()
        report["cleanup"] = True
    report["stage"] = "passed"


if __name__ == "__main__":
    result = {"stage": "guard"}
    try:
        probe(result)
    except Exception as error:
        result["failure"] = type(error).__name__
        print(json.dumps(result))
        sys.exit(1)
    print(json.dumps(result))
