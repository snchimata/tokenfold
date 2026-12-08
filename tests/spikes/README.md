# Python provider wrapper compatibility

This manual check tests one candidate technique for the 0.7 Python wrapper.
It uses pinned real SDK classes and an in-memory HTTP transport: no provider
account, real credential, native addon, or running service is needed.

Inside a disposable virtual environment, from the repository root:

```sh
python -m pip install --only-binary=:all: -r tests/spikes/python-provider-wrap.requirements.txt
python -B -W error::RuntimeWarning -m unittest discover -s tests/spikes -p python_provider_wrap_check.py -v
```

The probe qualifies copy-and-patch for these pins, not a shipped wrapper. The
preparation callback is a test stand-in; it does not qualify the Rust skeleton,
inline cap, or latency. Only OpenAI, Azure OpenAI, and base Anthropic client
classes are exercised, not Anthropic cloud variants or framework entry points.

The key distinction is that decorated async resource methods may look
synchronous until unwrapped for inspection. Anthropic's `messages.stream()`,
in contrast, is a synchronous factory even on the async client. Patch it
separately and return the provider's manager without awaiting or wrapping it.

## LangChain routing

Run this separate probe in the same disposable environment:

```sh
python -m pip install --only-binary=:all: -r tests/spikes/python-langchain-wrap.requirements.txt
python -B -W error::RuntimeWarning -m unittest discover -s tests/spikes -p python_langchain_wrap_check.py -v
```

| Pinned framework path | Observed SDK call | Reaches the copy-and-patch hook? |
| --- | --- | --- |
| ChatOpenAI ordinary Chat / Responses | `chat.completions.with_raw_response.create` / `responses.with_raw_response.create` | Yes |
| ChatOpenAI structured Pydantic result | `with_raw_response.parse` on Chat or Responses | No; original tool bytes go out unchanged |
| ChatAnthropic stream / async stream | `messages.with_raw_response.create(stream=True)`, not the provider's `messages.stream` factory | Yes |
| ChatAnthropic with explicit betas | `beta.messages.with_raw_response.create` | No; original tool bytes go out unchanged |

Use these results to choose where the framework adapter prepares tool messages.
Do not promise that wrapping a base SDK client covers its structured or beta
helpers. The mock exercises routing, not native preparation, provider behavior,
or the Beta 3 lowest/latest dependency matrix.
