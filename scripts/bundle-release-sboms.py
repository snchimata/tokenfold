"""Bundle just the target-specific CLI and proxy inventories, not the workspace."""
import hashlib
import io
import json
from pathlib import Path
import sys
import tarfile
import tomllib

from release_sboms import MAX_DOCUMENT_BYTES, decode_inventory, third_party_licenses


def bundle(output: Path, targets: list[str]) -> None:
    with Path("Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    inventories = []
    files = {}
    documents = {}
    for target in targets:
        for crate, binary in (("tokenfold-cli", "tokenfold"), ("tokenfold-proxy", "tokenfold-proxy")):
            path = Path("crates") / crate / f"{binary}_bin_{target}.cdx.json"
            with path.open("rb") as source:
                raw = source.read(MAX_DOCUMENT_BYTES + 1)
            name = f"{binary}-{target}.cdx.json"
            documents[name] = decode_inventory(raw, binary, target, version, path)
            inventories.append({"binary": binary, "target": target, "file": name,
                                "sha256": hashlib.sha256(raw).hexdigest()})
            files[name] = raw

    files["index.json"] = (json.dumps({
        "version": version, "inventories": inventories,
        "third_party_licenses": third_party_licenses(documents),
    }, indent=2) + "\n").encode()
    if len(files["index.json"]) > MAX_DOCUMENT_BYTES:
        raise ValueError("oversized SBOM index")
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
    except (OSError, ValueError, AttributeError, KeyError, TypeError) as error:
        sys.exit(str(error))
