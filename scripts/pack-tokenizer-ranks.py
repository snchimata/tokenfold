#!/usr/bin/env python3
"""Reproduce the source rank pairs from local tiktoken-rs 0.7.0 crate assets.

From the checkout root:
    python scripts/pack-tokenizer-ranks.py /path/to/cl100k_base.tiktoken /path/to/o200k_base.tiktoken
Add --check to regenerate in memory and compare without writing files.
"""

import argparse
import base64
import hashlib
from pathlib import Path


DEST = Path(__file__).resolve().parents[1] / "crates" / "tokenfold-core" / "tokenizers"
# Name, mergeable ranks, length-prefixed raw size, packed size, source SHA, packed SHA.
ASSETS = (
    (
        "cl100k_base", 100_256, 744_086, 389_025,
        "223921b76ee99bde995b7ff738513eef100fb51d18c93597a113bcffe865b2a7",
        "700fde0f2e034cff5895d7163ab11bfa753bd59615356b65d23fac696ccf1c4e",
    ),
    (
        "o200k_base", 199_998, 1_597_668, 822_828,
        "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d",
        "391b96d24c26711bc21ba64a8285aa6749c40679efea2a06d30eb2c3ae948c51",
    ),
)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def uleb(value):
    out = bytearray()
    while value >= 128:
        out.append((value & 127) | 128)
        value >>= 7
    out.append(value)
    return bytes(out)


def pack(source, name, ranks, raw_size, packed_size, input_sha, packed_sha):
    if sha256(source) != input_sha:
        raise ValueError(f"{name}: source does not match pinned tiktoken-rs 0.7.0 asset SHA-256")
    lines = source.splitlines()
    if len(lines) != ranks:
        raise ValueError(f"{name}: wrong rank count")
    codes = [uleb(n) for n in range(ranks + 129)]
    earlier = {}
    compact = bytearray()
    raw_len = 0
    for rank, line in enumerate(lines):
        encoded, number = line.split(b" ")
        token = base64.b64decode(encoded, validate=True)
        if number != str(rank).encode() or not 1 <= len(token) <= 128 or token in earlier:
            raise ValueError(f"{name}: invalid token at rank {rank}")
        raw_len += 1 + len(token)
        best = codes[len(token)] + token
        for split in range(1, len(token)):
            left, right = earlier.get(token[:split]), earlier.get(token[split:])
            if left is not None and right is not None:
                pair = codes[left + 129] + codes[right]
                # Ties keep the literal or the first split.
                if len(pair) < len(best):
                    best = pair
        compact.extend(best)
        earlier[token] = rank
    if raw_len != raw_size or len(compact) != packed_size or sha256(compact) != packed_sha:
        raise ValueError(f"{name}: generated asset does not match pinned sizes and SHA-256")
    return compact


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("cl100k_base", type=Path, help="local upstream cl100k_base.tiktoken")
    parser.add_argument("o200k_base", type=Path, help="local upstream o200k_base.tiktoken")
    parser.add_argument("--check", action="store_true", help="verify currently checked-in assets without writing")
    args = parser.parse_args()
    try:
        # Verify both pinned inputs and outputs before writing either file.
        generated = [
            (DEST / f"{pin[0]}.rankpairs", pack(path.read_bytes(), *pin), pin[-1])
            for path, pin in zip((args.cl100k_base, args.o200k_base), ASSETS)
        ]
        for dest, data, expected in generated:
            if args.check:
                if dest.read_bytes() != data:
                    raise ValueError(f"{dest.name}: checked-in bytes differ from deterministic output")
            else:
                dest.write_bytes(data)
            print(f"{expected}  {dest.name}")
    except (ValueError, OSError) as exc:
        parser.error(str(exc))


if __name__ == "__main__":
    main()
