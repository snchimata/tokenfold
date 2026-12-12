from tokenfold import JsonObject, prepare, prepare_request, restore
bad: JsonObject = prepare("text").output
invalid: str = prepare_request({"model": "m"}, protocol="openai_chat").output
prepare(b"bytes")
prepare({"x": 1}, representation="xml")
restore("text", target_tokens=10)
