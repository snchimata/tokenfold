"""Opt-in Strands tool-result preparation. Choose the hook or the model wrapper."""

from strands.hooks import AfterToolCallEvent, HookProvider, HookRegistry
from strands.models import Model

from ._tools import _PROTECTED, prepare_tool_result


def _prepare(call, result, on_receipt):
    if (type(call) is not dict or type(result) is not dict
            or result.get("status") != "success"
            or type(call.get("toolUseId")) is not str or not call["toolUseId"]
            or result.get("toolUseId") != call["toolUseId"]
            or "reasoningSignature" in call):
        return result
    name = call.get("name")
    if type(name) is not str or not name or name.casefold() in _PROTECTED:
        return result
    content = result.get("content")
    if type(content) is not list or len(content) != 1 or type(content[0]) is not dict:
        return result
    text = content[0].get("text")
    if len(content[0]) != 1 or type(text) is not str:
        return result
    output = prepare_tool_result(text, on_receipt=on_receipt)
    return result if output == text else {**result, "content": [{"text": output}]}


class TokenfoldHookProvider(HookProvider):
    """Replace successful results after execution, without mutating the tool's object."""

    def __init__(self, *, on_receipt=None):
        self.on_receipt = on_receipt

    def register_hooks(self, registry: HookRegistry, **kwargs) -> None:
        registry.add_callback(AfterToolCallEvent, self._after_tool)

    def _after_tool(self, event: AfterToolCallEvent) -> None:
        if event.exception is None and event.cancel_message is None and not event.retry:
            event.result = _prepare(event.tool_use, event.result, self.on_receipt)


class TokenfoldModel(Model):
    """Prepare only the newest paired tool results, leaving stored history unchanged."""

    def __init__(self, model: Model, *, on_receipt=None):
        self.model = model
        self.on_receipt = on_receipt

    def _prepare_messages(self, messages):
        if not isinstance(messages, list) or len(messages) < 2:
            return messages
        previous, latest = messages[-2:]
        if previous.get("role") != "assistant" or latest.get("role") != "user":
            return messages
        calls = {}
        for block in previous["content"]:
            if "toolUse" in block:
                call = block["toolUse"]
                key = call.get("toolUseId")
                if type(key) is not str or key in calls:
                    return messages
                calls[key] = call
        content = latest["content"]
        if any(set(block) != {"toolResult"} for block in content):
            return messages
        ids = [block["toolResult"].get("toolUseId") for block in content]
        if len(ids) != len(calls) or any(type(key) is not str for key in ids) or set(ids) != calls.keys():
            return messages
        changed = None
        for index, (key, block) in enumerate(zip(ids, content)):
            result = _prepare(calls[key], block["toolResult"], self.on_receipt)
            if result is not block["toolResult"]:
                if changed is None:
                    changed = content.copy()
                changed[index] = {"toolResult": result}
        if changed is None:
            return messages
        return [*messages[:-1], {**latest, "content": changed}]

    def stream(self, messages, *args, **kwargs):
        return self.model.stream(self._prepare_messages(messages), *args, **kwargs)

    def structured_output(self, output_model, prompt, *args, **kwargs):
        return self.model.structured_output(output_model, self._prepare_messages(prompt), *args, **kwargs)

    def update_config(self, **kwargs):
        return self.model.update_config(**kwargs)

    def get_config(self):
        return self.model.get_config()

    def init_agent(self, agent):
        return self.model.init_agent(agent)

    @property
    def model_info(self):
        return self.model.model_info

    async def count_tokens(self, *args, **kwargs):
        return await self.model.count_tokens(*args, **kwargs)

    async def summarize(self, *args, **kwargs):
        return await self.model.summarize(*args, **kwargs)
