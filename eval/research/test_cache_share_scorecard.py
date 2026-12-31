"""Synthetic usage only. A live_provider label exercises validation, not provenance."""
from contextlib import redirect_stderr, redirect_stdout
import hashlib
from io import StringIO
import json
from pathlib import Path
import tempfile
import unittest

import cache_share_scorecard as cache


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def fixture():
    def arm(provider, case, name):
        session = digest(f"{provider}-{case}-{name}")
        reads = 100 if name == "direct" else 96
        turns = []
        for i, cached in enumerate((0, reads)):
            turn = dict(input_sha256=digest(f"{case}-{i}"), prefix_sha256=digest(session),
                        response_ok=True, prompt_tokens=100, cache_read_tokens=cached)
            if provider == "anthropic":
                turn.update(prompt_tokens=0, cache_write_tokens=100 - cached)
            turns.append(turn)
        return dict(source="live_provider", session_sha256=session, agent="fixture",
                    agent_version="1.0", model=provider, turns=turns)

    return dict(schema="tokenfold.cache-share.v1", revision="a" * 40, proxy_sha256="b" * 64,
                providers={p: [{k: arm(p, i, k) for k in ("direct", "proxy")} for i in range(5)]
                           for p in ("anthropic", "openai")})


def isolated_fixture():
    data = fixture()
    data["schema"] = "tokenfold.cache-share.v2"
    for pairs in data["providers"].values():
        for pair in pairs:
            for arm in pair.values():
                for turn in arm["turns"]:
                    turn["namespace_sha256"] = digest("namespace:" + arm["session_sha256"])
    return data


class CacheShare(unittest.TestCase):
    def test_namespace_evidence(self):
        with self.assertRaises(ValueError):
            cache.score(fixture(), require_isolation=True)
        data = isolated_fixture()
        cache.score(data, require_isolation=True)
        turns = data["providers"]["openai"][0]["proxy"]["turns"]
        for bad in (digest(""), "invalid", digest("different")):
            turns[1]["namespace_sha256"] = bad
            with self.assertRaises(ValueError):
                cache.score(data)
        del turns[1]["namespace_sha256"]
        with self.assertRaises(ValueError):
            cache.score(data)

    def test_namespace_reuse_across_arms_pairs_and_providers(self):
        for provider, index, arm in (("anthropic", 0, "proxy"), ("anthropic", 4, "direct"),
                                     ("openai", 1, "proxy")):
            data = isolated_fixture()
            providers = data["providers"]
            namespace = providers["anthropic"][0]["direct"]["turns"][0]["namespace_sha256"]
            for turn in providers[provider][index][arm]["turns"]:
                turn["namespace_sha256"] = namespace
            with self.assertRaisesRegex(ValueError, "reused namespace"):
                cache.score(data)

    def test_isolation_cli_rejects_legacy_and_session_substitution(self):
        with tempfile.TemporaryDirectory() as root, redirect_stdout(StringIO()), redirect_stderr(StringIO()):
            path = Path(root) / "usage.json"
            args = ["--require-isolation", str(path)]
            path.write_text(json.dumps(fixture()))
            with self.assertRaises(SystemExit) as error:
                cache.main(args)
            self.assertEqual(error.exception.code, 2)
            data = isolated_fixture()
            path.write_text(json.dumps(data))
            self.assertEqual(cache.main(args), 0)
            arm = data["providers"]["anthropic"][0]["direct"]
            for turn in arm["turns"]:
                turn["namespace_sha256"] = arm["session_sha256"]
            with self.assertRaisesRegex(ValueError, "session ID"):
                cache.score(data)

    def test_exact_boundary_and_provider_accounting(self):
        for result in cache.score(fixture())["providers"].values():
            self.assertEqual(result["direct"], {"cache_read_tokens": 500, "input_tokens": 1000})
            self.assertEqual(result["proxy_share"], 0.48)
            self.assertEqual(result["delta_pp"], -2)
            self.assertEqual(result["status"], "pass")

    def test_weighted_per_provider_not_per_pair_or_rounded(self):
        data = fixture()
        data["providers"]["openai"][0]["proxy"]["turns"][0]["prompt_tokens"] += 1
        results = cache.score(data)["providers"]
        self.assertEqual(results["anthropic"]["status"], "pass")
        self.assertEqual(results["openai"]["proxy_share"], 480 / 1001)
        self.assertEqual(results["openai"]["status"], "fail")

    def test_baseline_first_turn_reads_alone_are_inconclusive(self):
        data = fixture()
        for pair in data["providers"]["openai"]:
            pair["direct"]["turns"].reverse()
            pair["proxy"]["turns"].reverse()
        self.assertEqual(cache.score(data)["providers"]["openai"]["status"], "inconclusive")

    def test_warm_reads_must_overlap_on_a_paired_workload(self):
        data = fixture()
        for pairs in data["providers"].values():
            for index, pair in enumerate(pairs):
                cold, warm = pair["direct" if index % 2 else "proxy"]["turns"]
                for key in ("cache_read_tokens", "cache_write_tokens"):
                    if key in cold:
                        cold[key], warm[key] = warm[key], cold[key]
        for result in cache.score(data)["providers"].values():
            self.assertEqual(result["delta_pp"], -2)
            self.assertEqual(result["status"], "inconclusive")

        data["providers"]["openai"][0] = fixture()["providers"]["openai"][0]
        results = cache.score(data)["providers"]
        self.assertEqual(results["openai"]["status"], "pass")
        self.assertEqual(results["anthropic"]["status"], "inconclusive")

    def test_cold_proxy_reads_cannot_mask_missing_warm_hits(self):
        data = fixture()
        for pair in data["providers"]["openai"]:
            cold, warm = pair["proxy"]["turns"]
            cold["cache_read_tokens"], warm["cache_read_tokens"] = 96, 0
        result = cache.score(data)["providers"]["openai"]
        self.assertEqual(result["delta_pp"], -2)
        self.assertEqual(result["status"], "inconclusive")
        cold["cache_read_tokens"] -= 1
        self.assertEqual(cache.score(data)["providers"]["openai"]["status"], "fail")

    def test_direct_and_proxy_cannot_share_a_session(self):
        data = fixture()
        pair = data["providers"]["openai"][0]
        pair["proxy"]["session_sha256"] = pair["direct"]["session_sha256"]
        with self.assertRaisesRegex(ValueError, "reused session"):
            cache.score(data)

    def test_distinct_sessions_cannot_replay_one_workload_five_times(self):
        data = fixture()
        first, second = data["providers"]["anthropic"][:2]
        for arm in ("direct", "proxy"):
            second[arm]["turns"] = first[arm]["turns"]
        with self.assertRaisesRegex(ValueError, "reused workload"):
            cache.score(data)

    def test_oversized_usage_cannot_outweigh_four_cold_proxy_sessions(self):
        for provider in cache.PROVIDERS:
            data = fixture()
            pairs = data["providers"][provider]
            for pair in pairs:
                pair["proxy"]["turns"][1]["cache_read_tokens"] = 0
            turn = pairs[0]["proxy"]["turns"][1]
            if provider == "openai":
                turn["prompt_tokens"] = 1_000_000_000
            turn["cache_read_tokens"] = 1_000_000_000
            self.assertEqual(cache.score(data)["providers"][provider]["status"], "pass")
            if provider == "openai":
                turn["prompt_tokens"] += 1
            turn["cache_read_tokens"] += 1
            with self.subTest(provider=provider), self.assertRaisesRegex(ValueError, "provider counter"):
                cache.score(data)

    def test_invalid_turns(self):
        for changes in ({"prompt_tokens": 0}, {"cache_read_tokens": 101},
                        {"cache_read_tokens": -1}, {"cache_read_tokens": True},
                        {"cache_read_tokens": None}, {"cache_read_tokens": 1.5},
                        {"cache_write_tokens": 0}, {"response_ok": False},
                        {"prefix_sha256": digest("")}, {"prefix_sha256": digest("changed")},
                        {"input_sha256": digest("changed")}, {"body": "private"}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                data = fixture()
                data["providers"]["openai"][0]["proxy"]["turns"][1].update(changes)
                cache.score(data)
        data = fixture()
        del data["providers"]["anthropic"][0]["proxy"]["turns"][0]["cache_write_tokens"]
        with self.assertRaises(ValueError):
            cache.score(data)

    def test_incomplete_or_mismatched_evidence(self):
        for mutate in (
            lambda data: data.pop("openai"),
            lambda data: data["anthropic"].pop(),
            lambda data: data["openai"].append(data["openai"][0]),
            lambda data: data["openai"].__setitem__(1, data["openai"][0]),
            lambda data: data["openai"][0]["direct"].update(source="loopback"),
            lambda data: data["openai"][0]["proxy"].update(model="different"),
            lambda data: data["openai"][1]["direct"].update(agent_version="2.0"),
            lambda data: data["openai"][0]["proxy"]["turns"].pop(),
            lambda data: data["openai"][0]["proxy"]["turns"].reverse(),
        ):
            with self.subTest(mutate=mutate), self.assertRaises(ValueError):
                data = fixture()
                mutate(data["providers"])
                cache.score(data)

    def test_command_exit_codes_and_no_input_echo(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "usage.json"
            data = fixture()
            with redirect_stdout(StringIO()) as out:
                path.write_text(json.dumps(data))
                self.assertEqual(cache.main([str(path)]), 0)
                self.assertEqual(json.loads(out.getvalue())["report_sha256"],
                                 hashlib.sha256(path.read_bytes()).hexdigest())
                data["providers"]["openai"][1]["proxy"]["turns"][1]["cache_read_tokens"] = 0
                path.write_text(json.dumps(data))
                self.assertEqual(cache.main([str(path)]), 1)
            self.assertNotIn("fixture", out.getvalue())
            text = json.dumps(data)
            for invalid in (text.replace('{"source":', '{"source":"private","source":', 1),
                            text + " " * cache.MAX_BYTES, text.replace("live_provider", "private")):
                path.write_text(invalid)
                with redirect_stderr(StringIO()) as err, self.assertRaises(SystemExit) as result:
                    cache.main([str(path)])
                self.assertEqual(result.exception.code, 2)
                self.assertNotIn("private", err.getvalue())


if __name__ == "__main__":
    unittest.main()
