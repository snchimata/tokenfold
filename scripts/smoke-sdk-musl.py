"""Smoke an installed musllinux wheel in a clean Alpine Python container."""

from importlib.metadata import distribution
import json
import sys
import sysconfig

from tokenfold import prepare, restore
from tokenfold.lowlevel import count

assert sys.platform == "linux" and "musl" in sysconfig.get_config_var("HOST_GNU_TYPE")
wheel = distribution("tokenfold").read_text("WHEEL")
assert "Tag: cp311-abi3-musllinux_1_2_" in wheel, wheel
value = {"answer": 42}
decision = prepare(value, target_tokens=32, require_target=True)
assert decision.exact and decision.budget_status == "met"
assert json.loads(restore(decision.output)) == value
assert count(decision.output).tokens == decision.tokens_after
