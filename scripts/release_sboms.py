"""Interpret the declared-license data from Tokenfold's pinned Cargo SBOMs."""
import json
from urllib.parse import parse_qs


MAX_DOCUMENT_BYTES = 8 * 1024 * 1024


def decode_inventory(raw, binary, target, version, context):
    if len(raw) > MAX_DOCUMENT_BYTES:
        raise ValueError(f"oversized SBOM: {context}")
    doc = json.loads(raw)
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
    choices = []
    for choice in component.get("licenses", []):
        if "expression" in choice:
            kind, value = "expression", choice["expression"]
        else:
            license_data = choice.get("license", {})
            kind = "id" if "id" in license_data else "name"
            value = license_data.get(kind)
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
            if local and name.startswith("tokenfold-") and purl.startswith(f"pkg:cargo/{name}@"):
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
