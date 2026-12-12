"""Read-only classification uses the same input corpus as the native detector."""

import json
from pathlib import Path

import pytest

from tokenfold import InputError, lowlevel as tokenfold

CORPUS = (
    Path(__file__).resolve().parents[1]
    / "crates/tokenfold-core/tests/fixtures/detector-corpus.jsonl"
)


def test_detect_agrees_for_text_and_bytes_on_the_labelled_corpus():
    for line in CORPUS.read_text(encoding="utf-8").rstrip("\n").split("\n"):
        expected, name, data = json.loads(line)
        if isinstance(data, str):
            actual = tokenfold.detect(data)
            assert tokenfold.detect(data.encode("utf-8")) == actual, name
        else:
            actual = tokenfold.detect(bytes(data))
        assert actual == expected or (
            expected == "code" and actual.startswith("code:")
        ), name


def test_detect_rejects_ambiguous_inputs_instead_of_guessing():
    assert tokenfold.detect(b"\x00\xff") == "binary"
    for invalid in (None, [0, 1], bytearray(b"{}"), "\ud800"):
        with pytest.raises(InputError):
            tokenfold.detect(invalid)
