from pathlib import Path
from typing import Literal, assert_type
from tokenfold import CountInput, Decision, DoctorReport, FormatHint, JsonObject, JsonValue, SavedContext, Tokenfold, doctor, prepare, prepare_request, restore
from tokenfold.lowlevel import TokenCount, count, detect
from tokenfold import ProtectHook, ProtectUnit

assert_type(prepare("text", target_tokens=10), Decision[str])
assert_type(prepare({"x": 1}).output, str)
hint: FormatHint = "code:rust"
assert_type(prepare("fn main() {}", format=hint).output, str)
assert_type(restore("text"), str)
assert_type(restore('{"input":[]}', protocol="openai_responses"), str)
assert_type(detect(b"{}"), str)
assert_type(count("text", encoding="cl100k_base"), TokenCount)

body: JsonObject = {"model": "gpt-4o", "messages": []}
assert_type(prepare_request(body, protocol="openai_chat"), Decision[JsonObject])
def protect(unit: ProtectUnit) -> bool:
    return unit.role == "tool" and unit.tool == "lookup" and unit.kind == "json_text" and unit.size > 0

veto: ProtectHook = protect
assert_type(Tokenfold(protect=veto).prepare_request(body, protocol="openai_chat", protect=veto), Decision[JsonObject])

def exact_counter(value: CountInput) -> tuple[int, Literal["exact"]]:
    return len(value.payload), "exact"

client = Tokenfold(counter=exact_counter)
assert_type(doctor(), DoctorReport)
assert_type(client.doctor(), DoctorReport)
assert_type(Tokenfold.from_config(Path("tokenfold.toml"), target_tokens=20), Tokenfold)
assert_type(client.prepare_request(body, protocol="openai_chat",
                                   policy={"compress_system": True, "min_unit_tokens": 20,
                                           "reserve_output_tokens": 4096}).output,
            JsonObject)
assert_type(client.wrap(object()), object)

assert_type(client.save({"task": [1]}, key="next", ttl=30), SavedContext)
assert_type(client.load("next"), JsonValue)
assert_type(client.keys(), list[str])
assert_type(client.delete("next"), bool)
