"""Fail before publication if an active registry package has version drift."""
import argparse
import ast
import json
from pathlib import Path
import re
import tomllib

RELEASE_VERSION = re.compile(r"([0-9]+\.[0-9]+\.[0-9]+)(?:-(alpha|beta|rc)\.(0|[1-9][0-9]*))?")


def sync_npm_platform_lock(root: Path) -> None:
    package_dir = root / "packages/tokenfold"
    manifest = json.loads((package_dir / "package.json").read_bytes())
    path = package_dir / "package-lock.json"
    lock = json.loads(path.read_bytes())
    packages = lock["packages"]
    locked_root = packages[""]
    version, optional = manifest["version"], manifest["optionalDependencies"]
    old_version = lock["version"]
    old_optional = locked_root["optionalDependencies"]
    if (not RELEASE_VERSION.fullmatch(version) or not optional or set(optional.values()) != {version}
            or optional.keys() != old_optional.keys() or set(old_optional.values()) != {old_version}
            or locked_root["version"] != old_version or lock["lockfileVersion"] != 3):
        raise ValueError("expected a version-only bump of the existing npm platform dependencies")
    for name in optional:
        entry = packages.get(f"node_modules/{name}", {})
        if (not name.startswith(("@tokenfold/cli-", "@tokenfold/native-")) or entry.get("version") != old_version
                or entry.get("optional") is not True or not entry.get("cpu") or not entry.get("os")
                or {"resolved", "integrity", "link"}.intersection(entry)):
            raise ValueError(f"expected an unresolved platform placeholder for {name}")
        entry["version"] = version
    lock["version"] = locked_root["version"] = version
    locked_root["optionalDependencies"] = optional
    path.write_text(json.dumps(lock, indent=2, ensure_ascii=False) + "\n", encoding="utf8", newline="\n")


def check(root: Path) -> str:
    def toml(path):
        return tomllib.loads((root / path).read_text(encoding="utf8"))
    def js(path):
        return json.loads((root / path).read_bytes())
    version = toml("Cargo.toml")["workspace"]["package"]["version"]
    release = RELEASE_VERSION.fullmatch(version)
    assert release, f"unsupported release version: {version}"
    base, phase, number = release.groups()
    python_version = base
    if phase:
        python_version += {"alpha": "a", "beta": "b", "rc": "rc"}[phase] + number
    proxy = toml("crates/tokenfold-proxy/Cargo.toml")["dependencies"]
    for name in ("tokenfold-core", "tokenfold-adapters"):
        assert proxy[name].get("version") == version, f"tokenfold-proxy must pin {name}"
    for path in (root / "crates").glob("*/Cargo.toml"):
        manifest = toml(path)
        assert manifest["package"]["version"] == {"workspace": True}, path
        for dep in manifest.get("dependencies", {}).values():
            if isinstance(dep, dict) and "path" in dep and "version" in dep:
                assert dep["version"] == version, path
    for package in toml("Cargo.lock")["package"]:
        if package["name"].startswith("tokenfold-") and "source" not in package:
            assert package["version"] == version, package["name"]
    npm = js("packages/tokenfold/package.json")
    server = js("server.json")
    assert server.get("name") == npm.get("mcpName") == "io.github.snchimata/tokenfold", "MCP registry name drift"
    assert server.get("version") == version, "MCP server version drift"
    packages = server.get("packages")
    assert isinstance(packages, list) and len(packages) == 1, "MCP descriptor must list one package"
    package = packages[0]
    assert package.get("version") == version, "MCP npm package version drift"
    assert package.get("identifier") == npm["name"], "MCP npm package name drift"
    assert package.get("registryType") == "npm" and package.get("registryBaseUrl") == "https://registry.npmjs.org", (
        "MCP descriptor must point to the public npm registry"
    )
    assert package.get("runtimeHint") == "npx" and package.get("transport") == {"type": "stdio"}, (
        "MCP npm package must launch npx over stdio"
    )
    assert package.get("packageArguments") == [{"type": "positional", "value": v} for v in ("mcp", "serve")], (
        "MCP npm package must launch mcp serve"
    )
    assert not package.get("runtimeArguments") and not package.get("environmentVariables"), (
        "MCP npm package must leave runtime arguments and environment to the host"
    )
    lock = js("packages/tokenfold/package-lock.json")
    assert npm["version"] == lock["version"] == lock["packages"][""]["version"] == version
    optional = npm["optionalDependencies"]
    assert optional and set(optional.values()) == {version}
    assert lock["packages"][""]["optionalDependencies"] == optional
    for name in optional:
        entry = lock["packages"]["node_modules/" + name]
        assert entry.get("version") == version, name
    natives = [js(path) for path in (root / "crates/tokenfold-node/npm").glob("*/package.json")]
    assert {m["name"] for m in natives} == {n for n in optional if n.startswith("@tokenfold/native-")}
    assert all(m["version"] == version for m in natives)
    runtime = toml("packages/tokenfold-select-runtime/pyproject.toml")["project"]
    assert runtime["version"] == python_version, f"Python runtime version must be {python_version}"
    source = root / "packages/tokenfold-select-runtime/src/tokenfold_select_runtime/__init__.py"
    module = ast.parse(source.read_text(encoding="utf8"))
    assert next(ast.literal_eval(n.value) for n in module.body if isinstance(n, ast.Assign)
                and any(isinstance(t, ast.Name) and t.id == "__version__" for t in n.targets)) == python_version
    python = toml("crates/tokenfold-py/pyproject.toml")["project"]
    assert python["dynamic"] == ["version"]
    major, minor, _ = base.split(".")
    spec = f"=={python_version}" if phase else f">={major}.{minor}.0,<{major}.{int(minor) + 1}.0"
    assert python["optional-dependencies"]["select"] == [f"tokenfold-select-runtime{spec}"], (
        f"Python select extra must use {spec}"
    )
    return version


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sync-npm-lock", action="store_true", help="update unresolved platform lock entries before checking")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    if args.sync_npm_lock:
        sync_npm_platform_lock(root)
    print(f"All active registry package versions agree: {check(root)}")
