"""Prepare checked JSON locally; the application decides whether to send it."""
import json

from tokenfold import prepare

decision = prepare({"answer": 42, "source": "example"}, target_tokens=32, require_target=True)
assert decision.output == '{"answer":42,"source":"example"}'
print(decision.output)
print(json.dumps(decision.receipt))
