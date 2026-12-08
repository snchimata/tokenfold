import json
from pathlib import Path
import unittest

from tokenfold._sdk import InputError
from tokenfold._sdk_lowlevel import count, detect, parse_report

FIXTURES = Path(__file__).resolve().parents[1] / "tests" / "fixtures"


class TestSdkLowlevel(unittest.TestCase):
    def test_pinned_counts_and_detector_share_the_sdk_fixtures(self):
        fixtures = json.loads((FIXTURES / "sdk-prepare" / "lowlevel.json").read_text(encoding="utf-8"))
        for case in fixtures:
            self.assertEqual(detect(case["text"]), case["kind"])
            self.assertEqual(detect(case["text"].encode()), case["kind"])
            self.assertEqual(count(case["text"]).tokens, case["o200k_base"])
            for encoding in ("o200k_base", "cl100k_base"):
                actual = count(case["text"], encoding=encoding)
                self.assertEqual((actual.tokens, actual.basis), (case[encoding], "exact"))
        self.assertEqual(detect(b"\x00\xff"), "binary")

    def test_report_uses_the_archived_reader(self):
        for suffix, version in [("v1", "1.0"), ("v2", "2.0"), ("v2_1", "2.1"), ("v2_9", "2.9")]:
            data = (FIXTURES / f"compression_report_{suffix}.json").read_bytes()
            self.assertEqual(parse_report(data).schema_version, version)
            self.assertEqual(parse_report(data.decode()).raw, parse_report(data).raw)
        archived = parse_report((FIXTURES / "compression_report_v1.json").read_bytes())
        self.assertEqual(archived.preset, "balanced")
        self.assertIsNone(archived.raw["retrieval"])
        future = parse_report((FIXTURES / "compression_report_v2_9.json").read_bytes())
        self.assertEqual(future.compressed_tokens, 27)
        self.assertNotIn("future_optional", future.raw)

    def test_refuses_invalid_options_and_never_echoes_receipt_content(self):
        for operation in [lambda: count("probe", encoding="not-installed"),
                          lambda: count("\ud800"), lambda: detect("\ud800"),
                          lambda: parse_report(b"\xff"),
                          lambda: parse_report('{"schema_version":"private-test-fixture"}')]:
            with self.assertRaises(InputError) as raised:
                operation()
            self.assertNotIn("private-test-fixture", str(raised.exception))

    def test_large_report_count_keeps_all_digits_in_python(self):
        raw = json.loads((FIXTURES / "compression_report_v2_9.json").read_bytes())
        raw["original_tokens"] = 2**53 + 1
        self.assertEqual(parse_report(json.dumps(raw)).original_tokens, 2**53 + 1)
