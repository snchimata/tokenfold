"""Generate the public Markdown index and full text. Run with --check in CI."""

import argparse
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
BASE = "https://raw.githubusercontent.com/snchimata/tokenfold/main/"
# Never glob docs/: a developer checkout also contains private design and release notes.
GUIDES = (
    "platform-support.md",
    "limitations.md",
    "security-model.md",
    "configuration.md",
    "sdk-migration.md",
    "integrations.md",
    "cache-layout.md",
    "asgi.md",
    "integrations/litellm.md",
    "vertex.md",
    "service.md",
    "container.md",
    "deployment.md",
    "observability.md",
    "gain.md",
    "output-savings.md",
    "troubleshooting.md",
)


def render(root):
    intro = "# Tokenfold\n\n> Local-first token compression for AI applications and agents."
    index = [intro, "", "## Guides", ""]
    full = [intro]
    for guide in GUIDES:
        path = root / "docs" / guide
        if path.resolve() != path:
            raise ValueError(f"refusing redirected guide: {guide}")
        text = path.read_text(encoding="utf-8").rstrip("\n")
        title, _, body = text.partition("\n")
        if not title.startswith("# ") or not title[2:].strip() or not body.strip():
            raise ValueError(f"missing heading or body: {guide}")
        url = f"{BASE}docs/{guide}"
        index.append(f"- [{title[2:]}]({url})")
        full.extend([f"Source: {url}", text])
    index.extend(["", "## Full text", "", f"- [All guides]({BASE}llms-full.txt)"])
    return {"llms.txt": "\n".join(index) + "\n", "llms-full.txt": "\n\n".join(full) + "\n"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    for name, text in render(ROOT).items():
        path = ROOT / name
        if path.is_symlink() or path.resolve() != path:
            raise SystemExit(f"refusing redirected output: {name}")
        data = text.encode("utf-8")
        if args.check:
            if not path.is_file() or path.read_bytes() != data:
                raise SystemExit(f"{name} is missing or stale; run python scripts/generate_llms.py")
        else:
            path.write_bytes(data)


if __name__ == "__main__":
    main()
