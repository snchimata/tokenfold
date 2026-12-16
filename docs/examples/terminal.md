# Replay two requests and measure the savings

**7,490 → 4,798 tokens.** Both requests carry the same [30-record JSON
response](../../examples/api_response.json). A local test server checks
every parsed value after the real Tokenfold proxy forwards it.

![Local proxy replay. Claude Messages and Codex Responses each preserve 30 records. The CLI reports 2,692 tokens saved, or 35.9%.](../assets/tokenfold-live-cli.gif)

The animation replays captured terminal output, with timing adjusted for
readability. The script prints the record checks; `tokenfold gain` reads the
actual local ledger. Counts cover both request bodies, not just JSON data.
No agent, provider, API key or model is involved.

## Try it locally

Use Bash and Python 3 with `tokenfold` and `tokenfold-proxy` on your PATH.
Start in the repository root with port 41889 free. In a new terminal,
create a temporary workspace so earlier activity cannot affect the totals:

```bash
demo=$(mktemp -d)
mkdir "$demo/examples"
cp examples/api_response.json "$demo/examples/"
cd "$demo"
export TOKENFOLD_DATA_DIR="$PWD" TOKENFOLD_CONFIG_DIR="$PWD"
export TOKENFOLD_ANALYTICS_LEDGER_DB="$PWD/ledger.db"
```

<details>
<summary>Save this script as <code>replay.py</code> in the temporary directory</summary>

```python
import http.client, http.server, json, subprocess, threading, time
from pathlib import Path

class Local(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        data = json.loads(body)
        tool = (data["messages"][-1]["content"][0]["content"] if "messages" in data
                else data["input"][-1]["output"])
        if json.loads(tool) != json.loads(source):
            raise ValueError("Changed tool output")
        label = "Claude Messages" if self.path == "/v1/messages" else "Codex Responses"
        print(f"{label}   {len(json.loads(tool)['results'])} records, all values match")
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"{}")

    def log_message(self, *args): pass

source = Path("examples/api_response.json").read_text(encoding="utf8")
question = "Which users have access?"
claude = dict(model="claude-haiku-4-5", max_tokens=80, messages=[
    dict(role="user", content=question),
    dict(role="assistant", content=[dict(type="tool_use", name="list", id="toolu_1", input={})]),
    dict(role="user", content=[dict(type="tool_result", tool_use_id="toolu_1", content=source)])])
codex = dict(model="gpt-5", input=[
    dict(role="user", content=question),
    dict(type="function_call", name="list", call_id="call_1", arguments="{}"),
    dict(type="function_call_output", call_id="call_1", output=source)])

host = "127.0.0.1"
with http.server.HTTPServer((host, 0), Local) as upstream:
    threading.Thread(target=upstream.serve_forever, daemon=True).start()
    proxy = subprocess.Popen(["tokenfold-proxy", "--bind", f"{host}:41889",
        "--upstream", f"http://{host}:{upstream.server_port}"], stderr=subprocess.DEVNULL)
    try:
        time.sleep(1)
        if proxy.poll() is not None: raise RuntimeError("Proxy failed to start")
        for route, payload in [("messages", claude), ("responses", codex)]:
            client = http.client.HTTPConnection(host, 41889, timeout=5)
            client.request("POST", "/v1/"+route, json.dumps(payload), {"Content-Type":"application/json"})
            result = client.getresponse()
            if result.status != 200 or result.read() != b"{}": raise RuntimeError("Replay failed")
            client.close()
        time.sleep(0.5)
    finally:
        proxy.terminate()
        proxy.wait()
        upstream.shutdown()
```

</details>

Run the replay once. Use `python3` if that's your interpreter name.

```bash
python replay.py
tokenfold gain | grep saved
```

Expected output with default settings:

```text
Claude Messages   30 records, all values match
Codex Responses   30 records, all values match
  tokens: 7490 -> 4798 (saved 2692, 35.9%)
```

Close the temporary terminal. In your usual shell, run
[`tokenfold gain --today`](../gain.md) to check your own traffic.
