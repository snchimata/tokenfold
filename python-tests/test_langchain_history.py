"""Optional history integration: local counts, no remote tracing."""

import json
import unittest
from dataclasses import replace
from importlib.util import find_spec


HAS_CORE = find_spec("langchain_core") is not None
if HAS_CORE:
    from langchain_core.chat_history import InMemoryChatMessageHistory
    from langchain_core.messages import HumanMessage, ToolMessage

    from tokenfold.integrations.langchain import TokenfoldCallbackHandler, TokenfoldChatMessageHistory
    from tokenfold.lowlevel import count


PRETTY = json.dumps({"rows": [{"private": i} for i in range(64)]}, indent=4)


@unittest.skipUnless(HAS_CORE, "install tokenfold[langchain]")
class HistoryTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.inner = InMemoryChatMessageHistory()
        self.old = [HumanMessage(content="query"), ToolMessage(content=PRETTY, tool_call_id="old")]
        self.recent = [HumanMessage(content="again"), ToolMessage(content=PRETTY, tool_call_id="new")]

    async def test_views_protect_recent_turn_and_forward_original_writes(self):
        history = TokenfoldChatMessageHistory(self.inner, 0, 1)
        history.add_messages(self.old)
        self.assertEqual(history.messages, self.old)
        await history.aadd_messages(self.recent)
        view = await history.aget_messages()
        self.assertEqual(view, history.messages)
        self.assertLess(len(view[1].content), len(PRETTY))
        self.assertEqual(json.loads(view[1].content), json.loads(PRETTY))
        self.assertEqual(view[2:], self.recent)
        view.clear()
        self.assertEqual(self.inner.messages[1].content, PRETTY)
        self.assertEqual(self.inner.messages, self.old + self.recent)
        await history.aclear()
        self.assertEqual(self.inner.messages, [])
        history.add_user_message("query")
        self.assertEqual(self.inner.messages, self.old[:1])
        history.clear()
        self.assertEqual(self.inner.messages, [])

    def test_local_threshold_and_numeric_only_metadata(self):
        self.inner.add_messages(self.old)
        size = sum(count(message.content).tokens for message in self.old)
        receipts = []
        below = TokenfoldChatMessageHistory(self.inner, size + 1, 0, on_receipt=receipts.append)
        self.assertEqual(below.messages, self.old)
        self.assertFalse(receipts)
        at = TokenfoldChatMessageHistory(self.inner, size, 0, on_receipt=receipts.append)
        self.assertNotEqual(at.messages, self.old)
        decision, = receipts
        metadata = {"existing": 1}
        handler = TokenfoldCallbackHandler(metadata)
        handler(decision)
        handler(replace(decision, tokens_before=None, receipt={"secret": PRETTY}))
        self.assertEqual(metadata, {"existing": 1, "tokenfold": {
            "receipts": 2, "counted": 1,
            "tokens_before": decision.tokens_before, "tokens_after": decision.tokens_after,
        }})

    def test_invalid_limits(self):
        for invalid in (-1, False, 1.5):
            with self.assertRaises(ValueError):
                TokenfoldChatMessageHistory(self.inner, invalid, 0)
            with self.assertRaises(ValueError):
                TokenfoldChatMessageHistory(self.inner, 0, invalid)
