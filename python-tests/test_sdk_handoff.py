import json
from pathlib import Path
import subprocess
import sys

from tempfile import TemporaryDirectory
import unittest

from tokenfold import InputError, MissingError, RefusedError, Tokenfold, UnavailableError


def assert_round_trip(test, tmp_path):
    value = {"z": [False, None, "日本語", 3.125], "a": {"int": 42}}
    with Tokenfold(store=True, namespace="handoff", data_dir=str(tmp_path)) as tf:
        saved = tf.save(value, key="project-2", ttl=120)
        assert saved == {"key": "project-2", "output": '{"z":[false,null,"日本語",3.125],"a":{"int":42}}'}
        assert tf.keys() == ["project-2"]
    child = subprocess.run(
        [sys.executable, "-X", "utf8", "-c", """
import json, sys
from tokenfold import Tokenfold
with Tokenfold(store=True, namespace="handoff", data_dir=sys.argv[1]) as tf:
    value = tf.load("project-2")
    assert list(value) == ["z", "a"]
    assert tf.delete("project-2")
    print(json.dumps(value))
""", str(tmp_path)], capture_output=True, text=True, check=True,
    )
    assert json.loads(child.stdout) == value
    with Tokenfold(store=True, namespace="handoff", data_dir=str(tmp_path)) as tf:
        with test.assertRaises(MissingError) as error:
            tf.load("project-2")
        assert error.exception.code == "not_found"
        assert tf.delete("project-2") is False


def assert_refusals(test, tmp_path):
    with Tokenfold() as tf, test.assertRaises(UnavailableError) as error:
        tf.keys()
    assert error.exception.code == "needs_store"
    secret = "ghp_" + "a" * 36
    with Tokenfold(store=True, data_dir=str(tmp_path)) as tf:
        for value, key in [({"token": secret}, None), ("ok", secret)]:
            with test.assertRaises(RefusedError) as error:
                tf.save(value, key=key)
            assert error.exception.code == "secret_detected"
            assert secret not in str(error.exception)
        with test.assertRaises(InputError) as error:
            tf.save({"private-key": 2**53})
        assert error.exception.code == "not_json"
        assert "private-key" not in str(error.exception)
        assert tf.keys() == []
    assert list(Path(tmp_path).iterdir()) == []


class TestSdkHandoff(unittest.TestCase):
    def test_process_round_trip(self):
        with TemporaryDirectory() as tmp_path:
            assert_round_trip(self, tmp_path)

    def test_typed_errors_without_writes(self):
        with TemporaryDirectory() as tmp_path:
            assert_refusals(self, tmp_path)

    def test_sdk_off_is_reread_before_handoff_touches_the_store(self):
        with TemporaryDirectory() as tmp_path:
            subprocess.run(
                [sys.executable, "-X", "utf8", "-c", """
import os, sys
from pathlib import Path
from tokenfold import Tokenfold, UnavailableError

root = Path(sys.argv[1])
with Tokenfold(store=True, data_dir=str(root)) as tf:
    os.environ["TOKENFOLD_SDK_OFF"] = "1"
    for call in (lambda: tf.save([1], key="task"), lambda: tf.load("task"), tf.keys,
                 lambda: tf.delete("task")):
        try:
            call()
        except UnavailableError as error:
            assert error.code == "env_off"
        else:
            raise AssertionError("disabled handoff unexpectedly succeeded")
    assert not list(root.iterdir())

    del os.environ["TOKENFOLD_SDK_OFF"]
    assert tf.save([1], key="task")["key"] == "task"
    os.environ["TOKENFOLD_SDK_OFF"] = "1"
    try:
        tf.delete("task")
    except UnavailableError as error:
        assert error.code == "env_off"
    else:
        raise AssertionError("disabled handoff deleted the original")
    del os.environ["TOKENFOLD_SDK_OFF"]
    assert tf.load("task") == [1]
""", tmp_path], check=True,
            )

    def test_repeated_value_over_limit_is_refused_before_encoding(self):
        from unittest.mock import patch

        value = ["x" * 4608]
        for _ in range(8):
            value = [value, value]
        with TemporaryDirectory() as tmp_path, Tokenfold(store=True, data_dir=tmp_path) as tf:
            original_dumps = json.dumps

            def require_bounded_input(candidate, *args, **kwargs):
                assert candidate is not value, "oversized handoff reached JSON encoding"
                return original_dumps(candidate, *args, **kwargs)

            with patch("tokenfold.types.json.dumps", require_bounded_input):
                with self.assertRaises(RefusedError) as error:
                    tf.save(value)
            assert error.exception.code == "too_large"
            assert list(Path(tmp_path).iterdir()) == []
