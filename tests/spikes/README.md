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
