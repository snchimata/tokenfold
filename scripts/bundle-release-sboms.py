"""Bundle just the target-specific CLI and proxy inventories, not the workspace."""
import hashlib
import io
import json
from pathlib import Path
import sys
import tarfile
import tomllib


def bundle(output: Path, targets: list[str]) -> None:
    with Path("Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    inventories = []
    files = {}
    for target in targets:
        for crate, binary in (("tokenfold-cli", "tokenfold"), ("tokenfold-proxy", "tokenfold-proxy")):
            path = Path("crates") / crate / f"{binary}_bin_{target}.cdx.json"
            raw = path.read_bytes()
            doc = json.loads(raw)
            metadata = doc.get("metadata", {})
            root = metadata.get("component", {})
            if (doc.get("bomFormat"), root.get("type"), root.get("name"), root.get("version")) != (
                "CycloneDX", "application", binary, version
            ) or not any(item.get("name") == "tokenfold-core" for item in doc.get("components", [])):
                raise ValueError(f"incorrect SBOM identity or dependencies: {path}")
            triples = [prop.get("value") for prop in metadata.get("properties", [])
                       if prop.get("name") == "cdx:rustc:sbom:target:triple"]
            if triples != [target]:
                raise ValueError(f"incorrect SBOM target: {path} (expected {target})")
            name = f"{binary}-{target}.cdx.json"
            inventories.append({"binary": binary, "target": target, "file": name,
                                "sha256": hashlib.sha256(raw).hexdigest()})
            files[name] = raw

    files["index.json"] = (json.dumps({"version": version, "inventories": inventories}, indent=2) + "\n").encode()
    output.parent.mkdir(parents=True, exist_ok=True)
    with tarfile.open(output, "w:gz") as archive:
        for name, data in sorted(files.items()):
            entry = tarfile.TarInfo(name)
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))


if __name__ == "__main__":
    if len(sys.argv) < 3 or len(set(sys.argv[2:])) != len(sys.argv[2:]):
        sys.exit("usage: bundle-release-sboms.py OUTPUT TARGET [TARGET ...] (unique targets)")
    try:
        bundle(Path(sys.argv[1]), sys.argv[2:])
    except (OSError, ValueError) as error:
        sys.exit(str(error))
