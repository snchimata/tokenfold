"""Smoke an installed musllinux wheel in a clean Alpine Python container."""

from importlib.metadata import distribution
import errno
import json
from pathlib import Path
import sys
import sysconfig
from types import SimpleNamespace

sdk = Path(sys.argv[1])
sys.path.insert(0, str(sdk))  # The first, writable install container used pip --target.

from tokenfold import Tokenfold, UnavailableError, prepare, prepare_request, restore
from tokenfold.lowlevel import count

assert sys.platform == "linux" and "musl" in sysconfig.get_config_var("HOST_GNU_TYPE")
for directory in (Path("/tmp"), sdk):
    try:
        with (directory / "tokenfold-smoke-write-probe").open("x"):
            raise AssertionError(f"Expected a read-only filesystem at {directory}")
    except OSError as error:
        assert error.errno == errno.EROFS, error

wheel = distribution("tokenfold").read_text("WHEEL")
assert "Tag: cp311-abi3-musllinux_1_2_" in wheel, wheel
value = {"answer": 42}
decision = prepare(value, target_tokens=32, require_target=True)
assert decision.exact and decision.budget_status == "met"
assert json.loads(restore(decision.output)) == value
assert count(decision.output).tokens == decision.tokens_after

original = '{ "rows" : [ 1, 2, 3, 4, 5 ] }'
body = {"model": "gpt-4o", "messages": [
    {"role": "assistant", "tool_calls": [{"id": "fixture", "type": "function",
      "function": {"name": "lookup", "arguments": "{}"}}]},
    {"role": "tool", "tool_call_id": "fixture", "content": original},
]}
prepared = prepare_request(body, protocol="openai_chat")
assert prepared.changed and prepared.output["messages"][1]["content"] == '{"rows":[1,2,3,4,5]}'
assert body["messages"][1]["content"] == original


class FakeOpenAI:
    def __init__(self, sends):
        self.sends = sends
        self.chat = SimpleNamespace(completions=SimpleNamespace(create=self.create))

    def copy(self):
        return type(self)(self.sends)

    def create(self, **kwargs):
        self.sends.append(kwargs)
        return kwargs


source = FakeOpenAI([])
with Tokenfold(policy={"deadline_ms": 3000}) as client:
    sent = client.wrap(source).chat.completions.create(**body)
assert len(source.sends) == 1 and sent is source.sends[0]
assert sent == prepared.output and sent["messages"][0] is body["messages"][0]
assert body["messages"][1]["content"] == original
try:
    client.prepare("closed")
except UnavailableError as error:
    assert error.code == "closed", error.code
else:
    raise AssertionError("context exit did not close the installed client")
