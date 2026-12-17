"""Prepare provider requests and tool data without sending anything."""
import json
from pathlib import Path

from tokenfold import prepare, prepare_request, restore

here = Path(__file__).parent
body = json.loads((here / "openai_payload.json").read_bytes())
request = prepare_request(body, protocol="openai_chat")
print("== OpenAI request ==")
print(request)

source = (here / "api_response.json").read_text(encoding="utf-8")
data = prepare(source, mode="observe")
assert data.output == source
print("== generic JSON preview ==")
print(data)

compact = prepare(source)
assert json.loads(compact.output) == json.loads(source)
print("== default JSON ==")
print(compact)

folded = prepare(source, representation="folded")
assert json.loads(restore(folded.output)) == json.loads(source)
print("== explicit folded ==")
print(folded)
