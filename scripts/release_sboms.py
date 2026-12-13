"""Interpret the declared-license data from Tokenfold's pinned Cargo SBOMs."""
import json
from urllib.parse import parse_qs


MAX_DOCUMENT_BYTES = 8 * 1024 * 1024
# Local package identities for the standalone binary SBOMs; keep in sync with Cargo.toml.
WORKSPACE_PACKAGES = frozenset(
    f"tokenfold-{suffix}" for suffix in (
        "adapters", "admin", "cli", "core", "image", "learn", "node", "output", "proxy", "py", "rag"
    )
)


def decode_json(raw, context):
    def unique_object(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON key {key!r} in {context}")
            result[key] = value
        return result

    return json.loads(raw, object_pairs_hook=unique_object)


def decode_inventory(raw, binary, target, version, context):
    if len(raw) > MAX_DOCUMENT_BYTES:
        raise ValueError(f"oversized SBOM: {context}")
    doc = decode_json(raw, context)
    metadata = doc.get("metadata", {})
    root = metadata.get("component", {})
    if (doc.get("bomFormat"), root.get("type"), root.get("name"), root.get("version")) != (
        "CycloneDX", "application", binary, version
    ) or not any(item.get("name") == "tokenfold-core" for item in doc.get("components", [])):
        raise ValueError(f"incorrect SBOM identity or dependencies: {context}")
    triples = [prop.get("value") for prop in metadata.get("properties", [])
               if prop.get("name") == "cdx:rustc:sbom:target:triple"]
    if triples != [target]:
        raise ValueError(f"incorrect SBOM target: {context} (expected {target})")
    return doc


def declared_choices(component, inventory):
    def one_field(data, fields):
        keys = data.keys() & fields if isinstance(data, dict) else ()
        if len(keys) != 1:
            raise ValueError(f"invalid declared license in {inventory}")
        key, = keys
        return key, data[key]

    declarations = component.get("licenses", [])
    if not isinstance(declarations, list):
        raise ValueError(f"invalid declared license list in {inventory}")
    choices = []
    for declaration in declarations:
        kind, value = one_field(declaration, {"expression", "license"})
        if kind == "license":
            kind, value = one_field(value, {"id", "name"})
        if not isinstance(value, str) or not value.strip():
            raise ValueError(f"invalid declared license in {inventory}")
        choices.append((kind, value))
    return tuple(sorted(choices))


def third_party_licenses(documents):
    grouped = {}
    for inventory, document in documents.items():
        for component in document["components"]:
            name, version, purl = (component.get(key) for key in ("name", "version", "purl"))
            if not all(isinstance(value, str) and value for value in (name, version, purl)):
                raise ValueError(f"missing package identity in {inventory}")
            _, _, qualifiers = purl.partition("?")
            local = any(url.startswith("file:") for url in parse_qs(qualifiers).get("download_url", []))
            if local and name in WORKSPACE_PACKAGES and purl.startswith(f"pkg:cargo/{name}@{version}?"):
                continue  # Cargo represents the Tokenfold workspace dependencies as local packages.
            if local:
                raise ValueError(f"unexpected non-workspace local package in {inventory}")
            key = (name, version, purl, declared_choices(component, inventory))
            grouped.setdefault(key, set()).add(inventory)
    return [
        {"name": name, "version": version, "purl": purl,
         "declared": [{kind: value} for kind, value in declarations],
         "inventories": sorted(inventories)}
        for (name, version, purl, declarations), inventories in sorted(grouped.items())
    ]


def check_notices(rows, packages):
    """Pause packaging for review when a shipped crate includes a NOTICE file."""
    import os
    from pathlib import Path

    def fail(error):
        raise error

    sources = {}
    for package in packages:
        if package["source"] == "registry+https://github.com/rust-lang/crates.io-index":
            sources[package["name"], package["version"]] = Path(package["manifest_path"]).parent
    if not rows:
        raise ValueError("empty third-party license report")
    for row in rows:
        key = row["name"], row["version"]
        root = sources.get(key)
        if not root or not root.is_dir() or row["purl"] != f"pkg:cargo/{key[0]}@{key[1]}":
            raise ValueError(f"cannot verify locked source for {key}")
        for folder, _, files in os.walk(root, onerror=fail):
            for name in files:
                if name.casefold().startswith("notice"):
                    path = (Path(folder) / name).relative_to(root)
                    raise ValueError(f"review third-party notice before release: {key} {path}")
    print(f"Checked {len(rows)} third-party license rows for packaged NOTICE files")


if __name__ == "__main__":
    import subprocess
    import sys
    import tarfile

    metadata = subprocess.check_output(["cargo", "metadata", "--locked", "--format-version", "1"])
    with tarfile.open(sys.argv[1], "r:gz") as bundle:
        index = decode_json(bundle.extractfile("index.json").read(), "index.json")
    check_notices(index["third_party_licenses"], json.loads(metadata)["packages"])
