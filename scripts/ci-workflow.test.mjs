import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import test from "node:test";

const workflow = readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");

function job(id) {
  const jobs = [...workflow.matchAll(/^  ([a-z][a-z0-9-]*):\s*$/gm)];
  const index = jobs.findIndex(match => match[1] === id);
  assert.notEqual(index, -1, `missing job: ${id}`);
  return workflow.slice(jobs[index].index, jobs[index + 1]?.index);
}

function sdkTargets(workflow) {
  // Count the platform entries, not values repeated in a matrix exclusion.
  return [...workflow.matchAll(/^\s+- \{os: [^,]+, target: ([\w-]+)[,}]/gm)].map(m => m[1]).sort();
}

test("CI and release lint check workflows with a verified actionlint binary", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const tool = readFileSync(new URL("./lint-workflows.sh", import.meta.url), "utf8");
  for (const lint of [job("lint"), release.match(/\n  lint:\n([\s\S]*?)(?=\n  \w)/)?.[1] ?? ""]) {
    assert.match(lint, /run: bash scripts\/lint-workflows\.sh/);
  }
  assert.match(tool, /actionlint\/releases\/download\/v1\.7\.12\/actionlint_1\.7\.12_linux_amd64\.tar\.gz/);
  assert.match(tool, /[a-f0-9]{64}.*\n.*sha256sum -c/);
});

test("CI and release security check the shipped native SDK and CLI dependency graphs", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  for (const security of [job("security"), release.match(/\n  security:\n([\s\S]*?)(?=\n  \w)/)?.[1] ?? ""]) {
    assert.match(security, /run: bash scripts\/check-sdk-dependency-boundary\.sh/);
  }
  const gate = readFileSync(new URL("./check-sdk-dependency-boundary.sh", import.meta.url), "utf8");
  assert.match(gate, /--edges normal,build/);
  for (const artifact of ["tokenfold-py", "tokenfold-node", "tokenfold-cli"]) {
    assert.match(gate, new RegExp(`^check -p ${artifact}\\b`, "m"));
  }
});

test("one Linux release build feeds both Node versions and evaluation", () => {
  assert.equal((workflow.match(/run: cargo build --release --locked -p tokenfold-cli/g) ?? []).length, 1);
  const producer = job("linux-binaries");
  assert.match(producer, /runs-on: ubuntu-latest/);
  assert.match(producer, /cargo build --release --locked -p tokenfold-cli -p tokenfold-proxy/);
  assert.match(producer, /actions\/upload-artifact@v7/);
  assert.match(producer, /name: linux-binaries\n\s+path:/);
  assert.match(producer, /if-no-files-found: error/);
  assert.match(producer, /target\/release\/tokenfold\n\s+target\/release\/tokenfold-proxy/);
  for (const id of ["node-api", "eval-harness"]) {
    const consumer = job(id);
    assert.match(consumer, /needs: linux-binaries/);
    assert.match(consumer, /runs-on: ubuntu-latest/);
    assert.match(consumer, /actions\/download-artifact@v8/);
    assert.match(consumer, /name: linux-binaries\n\s+path: target\/release/);
    assert.match(consumer, /chmod \+x target\/release\/tokenfold target\/release\/tokenfold-proxy/);
    assert.doesNotMatch(consumer, /cargo build --release --locked -p tokenfold-cli/);
  }
  assert.match(job("node-api"), /rust-toolchain@stable/);
  assert.match(job("node-api"), /run: npm run build:native/);
  assert.doesNotMatch(job("eval-harness"), /rust-toolchain/);
  assert.match(job("node-api"), /node: \[22, 24\]/);
  assert.match(job("node-api"), /TOKENFOLD_TEST_BINARY: \$\{\{ github.workspace \}\}\/target\/release\/tokenfold/);
  assert.match(job("eval-harness"), /TOKENFOLD_PROXY_BIN: \$\{\{ github.workspace \}\}\/target\/release\/tokenfold-proxy/);
});

test("stock Linux launcher qualification requires an opted-in same-repo PR", () => {
  const qualification = job("named-client-loopback");
  assert.match(qualification, /needs: linux-binaries/);
  assert.match(qualification, /github.event_name == 'pull_request' &&\s+github.event.pull_request.head.repo.full_name == github.repository &&\s+contains\(github.event.pull_request.labels.\*.name, 'named-client-loopback'\)/);
  assert.match(qualification, /runs-on: ubuntu-24\.04/);
  assert.match(qualification, /permissions:\n\s+contents: read/);
  assert.match(qualification, /persist-credentials: false/);
  assert.match(qualification, /actions\/download-artifact@v8\n\s+with:\n\s+name: linux-binaries/);
  assert.doesNotMatch(qualification, /cargo build|github-token:|run-id:|secrets\.|contents: write/);
});

test("stock Linux launcher qualification verifies native assets before loopback isolation", () => {
  const qualification = job("named-client-loopback");
  assert.match(qualification, /https:\/\/downloads\.claude\.ai\/claude-code-releases\/2\.1\.178\/linux-x64\/claude/);
  assert.match(qualification, /https:\/\/github\.com\/openai\/codex\/releases\/download\/rust-v0\.147\.0\/codex-package-x86_64-unknown-linux-musl\.tar\.gz/);
  assert.match(qualification, /sha256sum -c[\s\S]*[a-f0-9]{64}  claude\n\s+[a-f0-9]{64}  codex\.tar\.gz/);
  assert.ok(qualification.indexOf("sha256sum -c") < qualification.indexOf("tar -x"));
  assert.ok(qualification.indexOf("tar -x") < qualification.indexOf("sudo -n unshare"));
  assert.match(qualification, /chmod 0755 "\$stage"/);
  assert.match(qualification, /sudo -n unshare --net --mount --propagation private -- bash -euo pipefail/);
  assert.match(qualification, /ip link set lo up[\s\S]*map\(\.ifname\) == \["lo"\]/);
  assert.match(qualification, /ipv4=\$\(ip -4 route show default\)\s+ipv6=\$\(ip -6 route show default\)\s+test -z "\$ipv4\$ipv6"/);
  assert.match(qualification, /mount -o remount,bind,ro,nosuid,nodev/);
  assert.match(qualification, /setpriv --reuid=nobody --regid=nogroup --clear-groups[\s\S]*--no-new-privs[\s\S]*env -i/);
  assert.match(qualification, /python3 -B tests\/spikes\/claude_compaction_loopback\.py[\s\S]*python3 -B tests\/spikes\/codex_http_fallback\.py[\s\S]*--launcher/);
  assert.doesNotMatch(qualification, /sysctl|--interactive|--privileged/);
});

test("stock Linux launcher qualification runs the 602-second probe inside the existing isolation", () => {
  const qualification = job("named-client-loopback");
  assert.match(qualification, /^    timeout-minutes: 20$/m);
  assert.match(qualification, /install -m 0644 tests\/spikes\/\{[^}]*claude_stream_loopback[^}]*\}\.py/);
  const probes = qualification.split("<<'PROBES'\n")[1]?.split(/\n +PROBES\n/)[0];
  assert.match(qualification, /opencode-linux-x64-1\.19\.6\.tgz[\s\S]*[a-f0-9]{64}  opencode\.tgz[\s\S]*tar -xOzf/);
  assert.match(probes, /opencode_loopback\.py[\s\S]*--opencode "\$PWD\/opencode"/);
  assert.match(qualification, /gemini-cli-0\.73\.0\.tgz[\s\S]*[a-f0-9]{64}  gemini\.tgz\n\s+[a-f0-9]{64}  node\.tgz[\s\S]*tar -xzf/);
  assert.match(qualification, /2\.1\.337\/linux-x64\/claude[\s\S]*sha256sum -c[\s\S]*[a-f0-9]{64}  cloud\/claude/);
  assert.match(probes, /for backend in foundry vertex; do\s+python3 -B tests\/spikes\/claude_stream_loopback\.py[\s\\]+--claude "\$PWD\/cloud\/claude" .*--backend "\$backend"/);
  assert.match(probes, /gemini_loopback\.py[\s\S]*--gemini "\$PWD\/google\/gemini"/);
  assert.match(probes, /--launcher --mcp$/m);
  assert.match(probes, /--seconds 1 --mcp$/m);
  assert.match(probes, /} <\/dev\/null$/m);
  assert.match(probes, /python3 -B tests\/spikes\/claude_stream_loopback\.py \\\n\s+--claude "\$PWD\/claude" --tokenfold "\$PWD\/tokenfold\/tokenfold" --seconds 602$/m);
  assert.doesNotMatch(qualification, /continue-on-error:|TOKENFOLD_PROXY_UPSTREAM_TIMEOUT_SECS/);
});

test("offline release smoke runs unprivileged before artifact upload and docs cannot drift", () => {
  const linux = job("linux-binaries");
  assert.match(linux, /unshare --net[\s\S]*setpriv --reuid=[\s\S]*test_offline_routes\.py[\s\S]*target\/release\/tokenfold target\/release\/tokenfold-proxy[\s\S]*actions\/upload-artifact/);
  assert.match(linux, /[a-f0-9]{64}  \$stage\/prometheus\.deb.*sha256sum -c -[\s\S]*dpkg-deb --fsys-tarfile[\s\S]*test_offline_routes\.py[\s\S]*tokenfold-proxy "\$3"\s+' _ .*"\$stage\/usr\/bin\/promtool"/);
  assert.match(job("lint"), /generate_llms\.py --check/);
  assert.match(job("lint"), /\.devcontainer\/check\.py --pins-only/);
});

test("product service checks are restricted to labeled same-repo drafts", () => {
  for (const os of ["windows", "macos"]) {
    const id = os + "-product-service";
    const caller = job(id);
    const callee = readFileSync(new URL("../.github/workflows/" + id + ".yml", import.meta.url), "utf8");
    assert.ok(caller.includes("uses: ./.github/workflows/" + id + ".yml"));
    for (const scope of [caller, callee]) {
      assert.match(scope, /github\.event_name == 'pull_request' &&\s+github\.event\.pull_request\.draft &&\s+github\.event\.pull_request\.head\.repo\.full_name == github\.repository &&\s+contains\(github\.event\.pull_request\.labels\.\*\.name, 'product-service-qualification'\)/);
      assert.match(scope, /permissions:\s+contents: read/);
      assert.doesNotMatch(scope, /secrets:|: write|self-hosted/);
    }
    assert.match(callee, /persist-credentials: false/);
  }
});

test("Linux service probe uses a separate manager and a namespace-local TLS origin", () => {
  const qualification = job("named-client-loopback");
  const probe = readFileSync(new URL("../tests/spikes/systemd_loopback.sh", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  assert.match(qualification, /sudo -n systemd-run --quiet --wait --pipe --collect[\s\S]*Delegate=yes[\s\S]*unshare --mount --net --pid --fork --mount-proc --propagation private[\s\S]*systemd_loopback\.sh/);
  assert.match(probe, /test "\$\(readlink \/proc\/self\/ns\/net\)" != "\$2"/);
  assert.match(probe, /test "\$\(readlink \/proc\/self\/ns\/mnt\)" != "\$3"/);
  assert.match(probe, /setpriv --reuid=nobody[\s\S]*env -i[\s\S]*systemd --user/);
  assert.match(probe, /env -i[\s\S]*TOKENFOLD_CONFIG_DIR=\/tmp\/home\/\.config\/tokenfold[\s\S]*systemd --user[\s\S]*systemctl --user show-environment \| grep -Fx "TOKENFOLD_CONFIG_DIR=\$TOKENFOLD_CONFIG_DIR"/);
  assert.match(probe, /127\.0\.0\.1 localhost api\.anthropic\.com/);
  assert.match(qualification, /service_restart\}\.py "\$stage\/tests\/spikes\//);
  assert.match(probe, /python3 -I \/tmp\/fixture\/tests\/spikes\/service_restart\.py "\$cli"/);
  const hooks = path => JSON.parse(readFileSync(new URL("../plugins/" + path + "/hooks/hooks.json", import.meta.url), "utf8")).hooks;
  const claude = hooks("tokenfold-agent-hooks").SessionStart[0];
  assert.equal(claude.matcher, "^startup$");
  const copilot = hooks("tokenfold-copilot-hooks/com.github.copilot").sessionStart[0];
  for (const [name, command] of [["claude", claude.hooks[0].command], ["copilot", copilot.bash]]) {
    assert.ok(probe.includes(name + "_hook() {\n    " + command + "\n  }"));
    assert.ok(probe.includes("check_hook " + name + "_hook"));
  }
  assert.match(probe, /--seconds 1 --service-profile/);
  assert.equal(probe.match(/test "\$elapsed" -lt 10000/g)?.length, 2);
  assert.match(probe, /service uninstall[\s\S]*PASS: systemd lifecycle/);
});

test("stock Linux launcher long stream keeps only the client timeout explicit", () => {
  const probe = readFileSync(new URL("../tests/spikes/claude_stream_loopback.py", import.meta.url), "utf8");
  assert.doesNotMatch(probe, /TOKENFOLD_PROXY_UPSTREAM_TIMEOUT_SECS|--upstream-timeout-secs/);
  assert.match(probe, /API_TIMEOUT_MS=str\(\(hold \+ 98\) \* 1000\)/);
  assert.match(probe, /timeout=hold \+ 88/);
  assert.match(probe, /"launch", "claude", "--stateless"/);
  assert.match(probe, /FINAL_TEXT in result\["result"\]/);
  assert.match(probe, /len\(requests\) == 1 and len\(elapsed\) == 1 and elapsed\[0\] >= hold/);
});

test("raw proxy transport qualification runs only on a labeled same-repository PR", () => {
  const raw = job("raw-transport-qualification");
  assert.match(raw, /github.event_name == 'pull_request' &&\s+github.event.pull_request.head.repo.full_name == github.repository &&\s+contains\(github.event.pull_request.labels.\*\.name, 'raw-transport-qualification'\)/);
  assert.match(raw, /strategy:\n\s+fail-fast: false\n\s+matrix:\n\s+os: \[windows-latest, macos-15, macos-15-intel\]/);
  assert.match(raw, /runs-on: \$\{\{ matrix.os \}\}/);
  assert.match(raw, /^    timeout-minutes: 20$/m);
  assert.match(raw, /permissions:\n\s+contents: read/);
  assert.match(raw, /persist-credentials: false/);
  assert.doesNotMatch(raw, /continue-on-error:|secrets\.|contents: write|\|\| true/);
});

test("Task Scheduler evidence requires a labeled same-repository draft on hosted Windows", () => {
  const fixture = job("windows-service-qualification");
  assert.match(fixture, /github\.event_name == 'pull_request' &&\s+github\.event\.pull_request\.draft &&\s+github\.event\.pull_request\.head\.repo\.full_name == github\.repository &&\s+contains\(github\.event\.pull_request\.labels\.\*\.name, 'windows-service-qualification'\)/);
  assert.match(fixture, /permissions:\n      contents: read\n    runs-on: windows-2025/);
  assert.match(fixture, /if \('\$\{\{ runner\.environment \}\}' -ne 'github-hosted'\) \{ throw [\s\S]*persist-credentials: false/);
  assert.match(fixture, /cargo build --locked --release -p tokenfold-proxy --bin tokenfold-proxy --example tokenfold-supervisor[\s\S]*TOKENFOLD_WINDOWS_SERVICE_FIXTURE: '1'/);
  assert.match(fixture, /powershell\.exe -NoProfile -NonInteractive -File tests\/spikes\/windows_service_fixture\.ps1 -Proxy target\/release\/tokenfold-proxy\.exe -Supervisor target\/release\/examples\/tokenfold-supervisor\.exe/);
  const probe = readFileSync(new URL("../tests/spikes/windows_service_fixture.ps1", import.meta.url), "utf8");
  assert.match(probe, /\$action\.Path = \$supervisorExe[\s\S]*\$action\.Arguments = \[string\]\$port/);
  assert.match(probe, /\$request\.KeepAlive = \$false\s+try \{\s+\$response = \$request\.GetResponse\(\)[\s\S]*?\.ReadToEnd\(\)\s+\} finally \{ \$response\.Dispose\(\) \}\s+\}\s+catch \[Net\.WebException\]/);
  assert.match(probe, /\$next\.ParentId -ne \$first\.ParentId -or \$next\.ParentStart -ne \$first\.ParentStart/);
  assert.doesNotMatch(probe, /RestartCount|RestartInterval|\.Repetition|\.Run\(/);
  assert.doesNotMatch(fixture, /-Verb RunAs|continue-on-error:|secrets\.|: write|upload-artifact|ExecutionPolicy/i);
});

test("launchd evidence is confined to an opt-in, read-only same-repository Mac job", () => {
  const fixture = job("launchd-fixture-qualification");
  assert.match(fixture, /github.event_name == 'pull_request' &&\s+github.event.pull_request.head.repo.full_name == github.repository &&\s+contains\(github.event.pull_request.labels.\*\.name, 'launchd-fixture-qualification'\)/);
  assert.match(fixture, /os: \[macos-15, macos-15-intel\]/);
  assert.match(fixture, /permissions:\n\s+contents: read/);
  assert.match(fixture, /persist-credentials: false/);
  assert.match(fixture, /test "\$\{\{ runner.environment \}\}" = github-hosted[\s\S]*python3 -I tests\/spikes\/launchd_fixture\.py/);
  assert.ok(fixture.includes("github.event.pull_request.draft && contains(github.event.pull_request.labels.*.name, 'launchd-proxy-qualification')"));
  assert.match(fixture, /TOKENFOLD_LAUNCHD_PROXY: '1'[\s\S]*cargo build --locked --release -p tokenfold-proxy[\s\S]*RUNNER_ENVIRONMENT=github-hosted python3 -I tests\/spikes\/launchd_fixture\.py/);
  assert.match(job("test"), /python3 -B tests\/spikes\/test_launchd_fixture\.py/);
  assert.doesNotMatch(fixture, /sudo|continue-on-error:|secrets\.|: write|\|\| true|upload-artifact/);
});

test("native qualification requires exact transport and SDK passes even when a selector is missing", () => {
  const raw = job("raw-transport-qualification");
  assert.match(raw, /python -I scripts\/qualify-transport\.py\s+- name: Verify native WebSocket relay/);
  assert.ok(raw.includes("python -I -Werror scripts/qualify-websocket.py --proxy target/debug/tokenfold-proxy${{ runner.os == 'Windows' && '.exe' || '' }}"));
  assert.match(job("test"), /cargo test --workspace --locked[\s\S]*python3 -I -Werror scripts\/qualify-websocket\.py --proxy target\/debug\/tokenfold-proxy/);
  const script = new URL("./qualify-transport.py", import.meta.url);
  const source = readFileSync(script, "utf8");
  for (const name of [
    "ordinary_websocket_offer_gets_the_complete_http_fallback_response",
    "websocket_relay_requires_verified_tls_and_preserves_early_bytes",
    "retrieval_errors_deliver_full_bodies_on_raw_connection_close",
    "observed_blocks_survive_immediate_upstream_close",
    "retrieval_refusal_delivers_the_full_body_after_client_half_close",
    "a_refused_request_with_a_body_returns_the_refusal_instead_of_resetting",
    "a_full_worker_queue_refuses_a_normal_expect_request_before_continue",
    "launcher_eof_stops_admission_and_drains_or_forces_active_requests",
    "responses_search_folding_is_explicit_lossless_and_prefix_stable",
    "independent_upstream_phase_timeouts_preserve_response_and_measurement_boundaries",
    "upstream_retry_stops_sse_trickle_after_the_shared_deadline",
    "dashboard_and_config_are_private_read_only_and_self_contained",
    "close_signal_wins_over_subsequent_session_cancellation_for_queued_work",
  ]) assert.ok(source.includes('"' + name + '"'), name);
  const probe = `
import os, runpy, sys
runner = runpy.run_path(sys.argv[1])
check = runner["check"]
assert ("unix_signals_stop_admission_and_drain_or_force_active_requests" in runner["PROXY"]) == (os.name == "posix")
def result(text):
    return check([sys.executable, "-c", "print(" + repr(text) + ")"], ["expected"])
summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
assert result("test expected ... ok\\n" + summary)
assert not result("test other ... ok\\n" + summary)
assert not result("test result: ok. 0 passed; 0 failed; 0 ignored;")
assert not result("test expected ... ok")

# A failed concurrent round must fail qualification even if later rounds pass.
from unittest.mock import patch
calls = []
def record(command, names, threads=1):
    calls.append((names, threads))
    return len(calls) != 2
main = runner["main"]
# Only simulate Windows in the runner; argparse must see the host OS.
from types import SimpleNamespace
with patch.dict(main.__globals__, check=record, os=SimpleNamespace(name="nt")), patch.object(sys, "argv", ["probe"]):
    assert not main()
assert calls == [(runner["PROXY"], 1)] + [(runner["REFUSALS"], 2)] * 10 + [(runner["SDK"], 1)]
`;
  execFileSync(process.platform === "win32" ? "python" : "python3",
    ["-I", "-c", probe, fileURLToPath(script)]);
});

test("Windows distribution transport checks the shipping binary and rejects empty selections", () => {
  const release = job("windows-release-transport");
  const gate = text => text.match(/    if: >-\n(?:      .+\n)+/)[0];
  assert.ok(gate(release).includes("github.event_name"));
  assert.equal(gate(release), gate(job("raw-transport-qualification")));
  assert.match(release, /runs-on: windows-latest/);
  assert.match(release, /contents: read/);
  assert.doesNotMatch(release, /continue-on-error:|contents: write|secrets\./);
  assert.match(release, /--no-run[\s\S]+cargo build --release --locked --target \$target -p tokenfold-cli -p tokenfold-proxy[\s\S]+python -I scripts\/qualify-transport\.py --release "\$harness" "\$proxy"/);
  assert.match(release, /--release "\$harness" "\$proxy"\s+if \(\$LASTEXITCODE\) \{ exit \$LASTEXITCODE \}/);
  assert.match(release, /python -I -Werror scripts\/qualify-websocket\.py --proxy "\$proxy"\s+if \(\$LASTEXITCODE\) \{ exit \$LASTEXITCODE \}\s+if \(\(Get-FileHash \$proxy\).Hash -ne \$digest\) \{ throw/);
  const runner = readFileSync(new URL("./qualify-transport.py", import.meta.url), "utf8");
  assert.match(runner, /if not check\(\[harness\], \["distribution_proxy_matches_embedded_binary_path"\]\):\s+return False[\s\S]*for name in PROXY:/);
  assert.match(runner, /for name in PROXY:[\s\S]*passed &= check\(\[harness\], \[name\]\)[\s\S]*proxy\.read_bytes\(\)\).digest\(\) != digest/);
  assert.match(runner, /for _ in range\(10\):\s+passed &= check\(\[harness\], REFUSALS, threads=2\)\s+if hashlib\.sha256\(proxy\.read_bytes\(\)\)\.digest\(\) != digest/);
});

test("only superseded PR CI runs share a cancellation group", () => {
  // PR numbers and push-run IDs must stay disjoint even if their numeric values match.
  const group = (event, pr, run) => workflow.match(/^  group: (.+)$/m)[1]
    .replace("${{ github.workflow }}", "CI")
    .replace("${{ github.event_name }}", event)
    .replace("${{ github.event.pull_request.number || github.run_id }}", String(pr || run));
  assert.notEqual(group("pull_request", 7, 101), group("push", null, 7));
  assert.equal(group("pull_request", 7, 101), group("pull_request", 7, 102));
  assert.notEqual(group("push", null, 7), group("push", null, 8));
  assert.match(workflow, /group: ci-\$\{\{ github.workflow \}\}-\$\{\{ github.event_name \}\}-\$\{\{ github.event.pull_request.number \|\| github.run_id \}\}/);
  assert.match(workflow, /cancel-in-progress: \$\{\{ github.event_name == 'pull_request' \}\}/);
  assert.doesNotMatch(workflow, /paths-ignore:|if:.*cache-hit/);
});

test("required consumers fail on an unsuccessful producer instead of silently skipping", () => {
  for (const id of ["node-api", "eval-harness"]) {
    const consumer = job(id);
    assert.match(consumer, /if: \$\{\{ !cancelled\(\) \}\}/);
    assert.match(consumer, /LINUX_BUILD_RESULT: \$\{\{ needs.linux-binaries.result \}\}/);
    assert.match(consumer, /run: test "\$LINUX_BUILD_RESULT" = success/);
    assert.ok(consumer.indexOf("Require successful Linux build") < consumer.indexOf("actions/checkout"));
  }
});

test("Rust caches follow toolchain setup and only trusted main pushes save them", () => {
  for (const id of ["lint", "test", "windows-smoke", "linux-binaries", "coverage", "golden-cross-platform", "bench-smoke"]) {
    const block = job(id);
    assert.ok(block.indexOf("rust-toolchain@stable") < block.indexOf("Swatinem/rust-cache@v2"));
    assert.ok(block.indexOf("Swatinem/rust-cache@v2") < block.indexOf("- run: cargo"));
    assert.match(block, /key: \$\{\{ runner.os \}\}-\$\{\{ runner.arch \}\}/);
    assert.match(block, /save-if: \$\{\{ github.event_name == 'push' && github.ref == 'refs\/heads\/main' \}\}/);
  }
});

test("main collects exact seeded counters and network-isolated route timings", () => {
  assert.match(job("bench-smoke"), /python3 benchmarks\/check_seeded\.py\s+python3 benchmarks\/run --seed 42/);
  const routes = job("linux-binaries").split("- name: Paired loopback")[1];
  assert.match(routes, /if: >-\s+github\.event_name == 'push' \|\|\s+\(github\.event_name == 'pull_request' &&\s+github\.event\.pull_request\.head\.repo\.full_name == github\.repository &&\s+contains\(github\.event\.pull_request\.labels\.\*\.name, 'raw-transport-qualification'\)\)\s+run:/);
  assert.match(routes, /git rev-parse HEAD 'HEAD\^\{tree\}'\s+sha256sum target\/release\/tokenfold-proxy[^\n]*route-proxy\.sha256[\s\S]*unshare --net[\s\S]*measure_proxy_compression_cap\.py[\s\S]*--route-matrix --samples 21[\s\S]*sha256sum -c "\$RUNNER_TEMP\/route-proxy\.sha256"/);
});

test("the fixed 2 MB JSON benchmark stays in main and explicitly labeled diagnostics", () => {
  const bench = job("bench-smoke");
  assert.match(workflow, /^  push:\n    branches: \[main\]$/m);
  assert.match(bench, /^    if: github\.event_name == 'push'$/m);
  assert.match(bench, /^    continue-on-error: true$/m);
  assert.match(bench, /- name: C10 exact 2 MB JSON qualification\n +if: \$\{\{ !cancelled\(\) \}\}\n +run: cargo bench --locked -j 1 -p tokenfold-core --bench compression_bench -- --c10 42/);
  assert.match(bench, /run: cargo bench --workspace --locked/);
  assert.equal((workflow.match(/--c10 42/g) ?? []).length, 2);
});

test("the C24 planner latency profile runs only in the main benchmark lane", () => {
  const bench = job("bench-smoke");
  assert.match(bench, /^    if: github\.event_name == 'push'$/m);
  assert.match(bench, /- name: C24 exact 10k prose planner\n +if: \$\{\{ !cancelled\(\) \}\}\n +run: cargo bench --locked -j 1 -p tokenfold-core --bench compression_bench -- --c24/);
  assert.equal((workflow.match(/--c24/g) ?? []).length, 1);
});

test("the advisory main benchmark lane still runs the C13 no-write preview", () => {
  const bench = job("bench-smoke");
  assert.match(workflow, /^  push:\n    branches: \[main\]$/m);
  assert.match(bench, /^    if: github\.event_name == 'push'\n    continue-on-error: true$/m);
  assert.match(bench, /--c24\n      - name: C13 exact 1,000-row JSON preview\n        if: \$\{\{ !cancelled\(\) \}\}\n        run: cargo bench --locked -j 1 -p tokenfold-core --bench compression_bench -- --c13-preview$/m);
  assert.equal((bench.match(/--c13-preview\b/g) ?? []).length, 1);
});

test("Core latency diagnostics run only the selected bench profiles on labeled same-repo PRs", () => {
  const diagnostics = job("core-latency-diagnostics");
  assert.match(workflow, /^  pull_request:\n    branches: \[main\]\n\n/m);
  assert.match(diagnostics, /github.event_name == 'pull_request' &&\s+github.event.pull_request.head.repo.full_name == github.repository &&\s+contains\(github.event.pull_request.labels\.\*\.name, 'core-latency-diagnostics'\)/);
  assert.match(diagnostics, /permissions:\n      contents: read/);
  assert.match(diagnostics, /persist-credentials: false/);
  assert.doesNotMatch(diagnostics, /matrix:|continue-on-error:|pull_request_target/);
  assert.deepEqual(
    [...diagnostics.matchAll(/cargo bench (.*)/g)].map(([, args]) => args.replace(/\)"$/, "")),
    ["--locked -j 1 -p tokenfold-core --bench compression_bench -- --deadline-probe",
     "--locked -j 1 -p tokenfold-core --bench compression_bench -- --c13-preview",
    "--locked -j 1 -p tokenfold-core --bench compression_bench -- --c13-durable 5",
     "--locked -j 1 -p tokenfold-core --bench compression_bench -- --c10 42",
     "--locked -j 1 -p tokenfold-core --bench detector_bench"],
  );
  assert.match(diagnostics, /id: deadline_probe/);
  assert.match(diagnostics, /!cancelled\(\) && \(steps.deadline_probe.outcome == 'success' \|\| steps.deadline_probe.outcome == 'failure'\)/);
  assert.match(diagnostics, /within_tolerance/);
  assert.match(diagnostics, /\$GITHUB_STEP_SUMMARY/);
  assert.match(diagnostics, /- name: C10 exact 2 MB JSON diagnostic \(21 warm samples\)\n +if: \$\{\{ !cancelled\(\) && \(steps.deadline_probe.outcome == 'success' \|\| steps.deadline_probe.outcome == 'failure'\) \}\}\n +run: \|\n[\s\S]*peak live allocation including input \(not RSS\)[\s\S]*shared-runner candidate sample does not qualify RC or GA\.[\s\S]*\n +cargo bench --locked -j 1 -p tokenfold-core --bench compression_bench -- --c10 42$/m);
  assert.equal((workflow.match(/--c13-preview\b/g) ?? []).length, 2);
});

test("C13 durable publication is a distinct advisory probe without a new latency gate", () => {
  const diagnostics = workflow.match(/\n  core-latency-diagnostics:\n([\s\S]*?)\n  sdk-artifacts:/)?.[1];
  assert.ok(diagnostics);
  assert.match(diagnostics, /--c13-preview/);
  assert.match(diagnostics, /--c13-durable 5/);
  const probe = readFileSync(new URL("../crates/tokenfold-core/tests/fixtures/c13.rs", import.meta.url), "utf8");
  assert.match(probe, /"profile": "c13-durable"/);
  assert.match(probe, /"publication_and_restoration_verified": true/);
});

test("the C7 deadline diagnostic rejects incomplete probe data before summarizing timing", () => {
  const diagnostics = job("core-latency-diagnostics");
  const validation = diagnostics.match(/if ! jq -es '([\s\S]+?)' <<< "\$probe" >\/dev\/null; then\n[^\n]+\n\s+exit 1\n\s+fi\n\s+jq -er/);
  assert.ok(validation, "malformed output must fail before the summary");
  assert.match(validation[1], /length == 1/);
  assert.match(validation[1], /\.deadline_ms == 25 and \.ceiling_ms == 27\.5/);
  assert.match(validation[1], /type == "array" and[\s\S]+\(map\(\.layout\) \| sort\) ==\s+\["large_compact", "large_pretty", "large_pretty_redaction", "small_pretty"\]/);
  assert.match(validation[1], /\.samples \| type == "array" and length == 3 and\s+all\(\.\[\]; \(\.elapsed_ms \| type == "number" and \. >= 0\)/);
  assert.match(validation[1], /\(\.within_tolerance \| type\) == "boolean" and\s+\.within_tolerance == \(\.elapsed_ms <= \$limit\)/);
});

test("each core mode fixture must pass its own latency gate on PRs and main", () => {
  const gate = job("transform-latency");
  assert.match(gate, /cargo bench --locked -p tokenfold-core --bench compression_bench -- --transforms$/m);
  assert.doesNotMatch(gate, /continue-on-error:|\bif:|\|\| true/);
});

test("the C16 reversible search planner runs in the advisory main benchmark lane", () => {
  const bench = job("bench-smoke");
  assert.match(workflow, /^  push:\n    branches: \[main\]$/m);
  assert.match(bench, /^    if: github\.event_name == 'push'\n    continue-on-error: true$/m);
  assert.match(bench, /--c13-preview\n      - name: C16 exact 1,000-hit reversible search planner\n        if: \$\{\{ !cancelled\(\) \}\}\n        run: cargo test --locked --profile bench -j 1 -p tokenfold-core --lib search_selection_latency_for_thousand_hits -- --ignored --nocapture$/m);
  assert.equal((workflow.match(/search_selection_latency_for_thousand_hits\b/g) ?? []).length, 1);
});

test("required test, platform, binding, safety and fidelity lanes remain", () => {
  for (const id of ["contextdoctor", "lint", "test", "windows-smoke", "sdk-artifacts", "node-api", "coverage", "golden-cross-platform", "security", "bench-smoke", "fidelity-smoke", "eval-harness"]) job(id);
  assert.match(job("lint"), /cargo fmt --all --check/);
  assert.match(job("lint"), /python3 scripts\/check-release-versions\.py/);
  assert.match(job("lint"), /cargo clippy --workspace --all-targets -- -D warnings/);
  assert.match(job("test"), /cargo test --workspace --locked/);
  assert.match(job("windows-smoke"), /runs-on: windows-latest/);
  assert.match(job("sdk-artifacts"), /uses: \.\/\.github\/workflows\/sdk-artifacts\.yml/);
  assert.match(job("contextdoctor"), /python: \["3.9", "3.12"\]/);
  assert.match(job("contextdoctor"), /python eval\/test_contextdoctor_run\.py/);
  assert.match(job("golden-cross-platform"), /os: \[macos-15, macos-15-intel, ubuntu-latest\]/);
  assert.match(job("security"), /cargo deny check advisories bans licenses sources/);
  assert.match(job("security"), /gitleaks\/gitleaks-action@v2/);
  assert.match(job("fidelity-smoke"), /python eval\/run_fidelity.py --gate --profile smoke-first-consumer/);
  assert.match(job("eval-harness"), /TOKENFOLD_LEARNED_MODULE: json/);
  assert.match(job("eval-harness"), /python eval\/run_baselines.py --gate/);
  assert.match(job("eval-harness"), /python eval\/audit_quality_sample.py --check/);
});

test("existing CI jobs exercise the full Rust workspace on all three operating systems", () => {
  const workspace = "cargo test --workspace --locked";
  assert.match(job("test"), /runs-on: ubuntu-latest[\s\S]*?run: cargo test --workspace --locked/);
  assert.match(job("windows-smoke"), /^      - run: cargo test --workspace --locked$/m);
  const macAndLinux = job("golden-cross-platform");
  assert.match(macAndLinux, /strategy:\s+fail-fast: false/);
  assert.match(macAndLinux, /os: \[macos-15, macos-15-intel, ubuntu-latest\]/);
  assert.ok(macAndLinux.includes(`- run: ${workspace} -- golden\n        if: runner.os == 'Linux'\n`));
  assert.match(macAndLinux, /run: cargo test -p tokenfold-core --locked --features hf-tokenizer --test model_tokenizers -j 1/);
  assert.ok(macAndLinux.includes(`if: runner.os == 'macOS'\n        run: ${workspace}\n`));
});

test("opt-in content preparation runs on all native platforms", () => {
  assert.ok(job("test").includes("run: &content-tests cargo test --locked -p tokenfold-image -p tokenfold-cli -p tokenfold-core -p tokenfold-adapters --features tokenfold-cli/image-resize,tokenfold-cli/docs,tokenfold-cli/html --lib --bin tokenfold --test prepare_images --test documents --test sdk_prepare --test provider_wire"));
  assert.match(job("windows-smoke"), /^        run: \*content-tests$/m);
  assert.ok(job("golden-cross-platform").includes("if: runner.os == 'macOS'\n        run: *content-tests"));
});

test("only macOS golden jobs emit line-table-only test debug info", () => {
  const golden = job("golden-cross-platform");
  assert.ok(golden.includes("\n    env:\n      CARGO_PROFILE_TEST_DEBUG: ${{ startsWith(matrix.os, 'macos-') && 'line-tables-only' || 'full' }}\n"));
  assert.equal((workflow.match(/CARGO_PROFILE_TEST_DEBUG:/g) ?? []).length, 1);
});

test("Linux SDK wheels use pinned manylinux tooling without the release-archive installer", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const build = readFileSync(new URL("build-manylinux-wheel.sh", import.meta.url), "utf8");
  const publish = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  for (const workflow of [sdk, publish]) {
    assert.match(workflow, /if: runner\.os == 'Linux'\s+shell: bash\s+env:\s+WHEEL_TARGET: .*\s+run: bash scripts\/build-manylinux-wheel\.sh/);
    assert.equal((workflow.match(/TOKENFOLD_WHEEL_TARGET:/g) ?? []).length, 2);
  }
  assert.match(build, /ghcr\.io\/pyo3\/maturin:v[\d.]+@sha256:[a-f0-9]{64}/);
  assert.match(build, /build --release --locked --target "\$WHEEL_TARGET" --compatibility manylinux2014/);
  assert.match(build, /--network none[\s\S]*glibc 2\.17[\s\S]*311 313[\s\S]*tokenfold\.prepare/);
  assert.match(sdk, /if: matrix\.runtime\.python == '3\.13'\s+shell: bash\s+run: python -I scripts\/smoke-wheel-upgrade\.py dist\/\*\.whl/);
  assert.match(sdk, /export TOKENFOLD_TEST_PRIOR_DIR=[\s\S]*tokenfold-0\.6\.2\.tgz[\s\S]*native-\$platform-0\.6\.2\.tgz[\s\S]*npm test/);
  assert.equal(sdk.split('python -m pytest python-tests -q --junitxml="$RUNNER_TEMP/sdk.xml"\n          python -I scripts/check-sdk-close.py "$RUNNER_TEMP/sdk.xml"').length - 1, 3);
  assert.match(sdk, /if: runner\.os != 'Linux'\s+uses: PyO3\/maturin-action@v1/);
  assert.match(sdk, /python -m pip install --no-deps dist\/\*\.whl\s+python -m pytest python-tests -q/);
});

test("both installed Node lanes require a worker interpreter before running close tests", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const setup = `          TOKENFOLD_TEST_PYTHON="$(python -c 'import sys; print(sys.executable)')"
          test -n "$TOKENFOLD_TEST_PYTHON"
          export TOKENFOLD_TEST_PYTHON
          export TOKENFOLD_TEST_PARITY_PYTHON="$TOKENFOLD_TEST_PYTHON"`;
  assert.equal(sdk.split(setup).length - 1, 2);
});

test("optional SDK lanes exercise FastAPI and Bedrock without skips", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const lane = sdk.slice(sdk.indexOf("Optional agent integrations"), sdk.indexOf("LiteLLM pre-call hook"));
  assert.ok(lane.includes("deps=(langgraph openai-agents fastapi botocore)"));
  assert.ok(lane.includes("test_sdk_asgi.py::test_documented_fastapi_registration_rewrites_only_the_request"));
  assert.ok(lane.includes("test_sdk_bedrock.py::TestBedrockPreparation::test_aws_serializer_accepts_the_prepared_kwargs_for_both_operations"));
  assert.ok(lane.includes('findall(".//skipped")'));
});

test("Python SDK artifact gates exercise the 3.11 floor and reuse the release wheel", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const publish = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  assert.match(sdk, /python: '3\.11', node: 22/);
  assert.match(sdk, /Lightweight runtime package without ML\s+if: matrix\.runtime\.python != '3\.11'/);
  assert.match(sdk, /installed sdist \(Python 3\.11\)/);
  const wheels = publish.slice(publish.indexOf("\n  python-wheels:"), publish.indexOf("\n  python-sdist:"));
  assert.match(wheels, /python-version: "3\.11"[\s\S]*?Install and test wheel on Python 3\.11/);
  assert.match(wheels, /python-version: "3\.13"[\s\S]*?Verify abi3 wheel on Python 3\.13/);
  assert.equal((wheels.match(/uses: PyO3\/maturin-action/g) ?? []).length, 1);
  assert.equal((wheels.match(/dist\/\*\.whl\s*\r?\n\s*python -m pytest/g) ?? []).length, 2);
});

test("one existing installed wheel lane verifies the pinned official Python provider SDKs", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const marker = "      - name: Verify installed Python provider wrappers\n";
  const start = sdk.indexOf(marker);
  const install = sdk.indexOf("      - name: Install current wheel, not checkout code\n");
  assert.ok(install >= 0 && start > install && start < sdk.indexOf("\n  musl:"));
  assert.equal(sdk.split(marker).length, 2);
  const next = sdk.indexOf("\n      - ", start + marker.length);
  const step = sdk.slice(start, next);
  assert.match(step, /if: matrix\.platform\.target == 'x86_64-pc-windows-msvc' && matrix\.runtime\.python == '3\.13'/);
  assert.match(step, /timeout-minutes: 5/);
  assert.match(step, /TOKENFOLD_TEST_INSTALLED_WHEEL: '1'/);
  assert.match(step, /python -m pip install -r tests\/spikes\/python-provider-wrap\.requirements\.txt\n +python tests\/spikes\/python_sdk_wrap_native_check\.py -v/);
  assert.doesNotMatch(step, /continue-on-error|cargo|maturin/);
  const pins = readFileSync(new URL("../tests/spikes/python-provider-wrap.requirements.txt", import.meta.url), "utf8");
  for (const name of ["openai", "anthropic", "httpx2"]) {
    assert.match(pins, new RegExp(`^${name}==\\d+\\.\\d+\\.\\d+\\s*$`, "m"));
  }
});

test("SDK jobs use their installed Rust toolchain instead of a runner alias", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const version = sdk.match(/^  RUSTUP_TOOLCHAIN: ([\d.]+)$/m)?.[1];
  assert.ok(version, "SDK workflow must select the installed toolchain");
  const installed = [...sdk.matchAll(/uses: dtolnay\/rust-toolchain@([\d.]+)/g)];
  assert.equal(installed.length, 2);
  assert.ok(installed.every(match => match[1] === version));
  const workspace = readFileSync(new URL("../rust-toolchain.toml", import.meta.url), "utf8");
  const channel = workspace.match(/^channel = "([\d.]+)"$/m)?.[1];
  assert.ok(version.startsWith(`${channel}.`));
});

test("each macOS SDK lane retains both installed runtime checks without rebuilding", () => {
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  assert.match(sdk, /exclude:\s+- platform: \{os: macos-15-intel, target: x86_64-apple-darwin\}\s+runtime: \{python: '3\.11', node: 22\}/);
  assert.match(sdk, /- platform: \{os: macos-15, target: aarch64-apple-darwin\}\s+runtime: \{python: '3\.11', node: 22\}/);
  assert.match(sdk, /name: Fingerprint the macOS SDK build\s+if: runner\.os == 'macOS'[\s\S]*?shasum -a 256 dist\/\*\.whl/);
  assert.match(sdk, /name: macOS Python 3\.11 setup\s+if: runner\.os == 'macOS'[\s\S]*?python-version: '3\.11'/);
  assert.match(sdk, /name: macOS Node 22 setup\s+if: runner\.os == 'macOS'[\s\S]*?node-version: 22/);
  const floor = sdk.slice(sdk.indexOf("      - name: Test the macOS SDK runtime floor"), sdk.indexOf("\n  musl:"));
  assert.match(floor, /if: runner\.os == 'macOS'/);
  assert.match(floor, /python -m pip install --no-deps dist\/\*\.whl\s+python -m pytest python-tests -q/);
  assert.match(floor, /python examples\/sdk_fit\.py\s+python scripts\/check-release-versions\.py\s+python scripts\/test_release_versions\.py/);
  assert.match(floor, /TOKENFOLD_TEST_PARITY_PYTHON[\s\S]*?npm test/);
  assert.match(floor, /shasum -a 256 -c .*tokenfold-sdk-artifacts\.sha256/);
  assert.doesNotMatch(floor, /maturin|cargo build|npm run build:native|continue-on-error/);
  assert.ok(floor.indexOf("shasum -a 256 -c") < floor.indexOf("actions/upload-artifact"));
});

test("bounded hosted validation caps jobs and artifact retention without skipping checks", () => {
  for (const id of ["test", "windows-smoke"]) assert.match(job(id), /^    timeout-minutes: 20$/m);
  for (const id of ["contextdoctor", "lint", "linux-binaries", "node-api", "coverage", "security", "bench-smoke", "fidelity-smoke", "eval-harness"]) assert.match(job(id), /^    timeout-minutes: 10$/m);
  assert.ok(job("golden-cross-platform").split("\n").includes("    timeout-minutes: ${{ matrix.os == 'macos-15-intel' && 35 || matrix.os == 'macos-15' && 15 || 10 }}"));
  assert.equal((workflow.match(/^          retention-days: 1$/gm) ?? []).length, 2);
  const security = readFileSync(new URL("../.github/workflows/security-analysis.yml", import.meta.url), "utf8");
  const codeql = security.slice(security.indexOf("  codeql:"), security.indexOf("  parser-property-stress:"));
  assert.match(codeql, /^    timeout-minutes: 10$/m);
  assert.match(codeql, /language: \[rust, javascript-typescript, python\]/);
});

test("the release SBOM step runs on PRs and covers every released target", () => {
  const script = readFileSync(new URL("./sbom-per-target.sh", import.meta.url), "utf8");
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  const releaseTargets = [...release.matchAll(/^\s+- target: (\S+)$/gm)].map(m => m[1]).sort();
  const scriptTargets = script.match(/TARGETS=\(([^)]*)\)/)[1].split(/\s+/).filter(Boolean).sort();
  assert.ok(releaseTargets.length > 0);
  assert.deepEqual(scriptTargets, releaseTargets);
  assert.match(release, /run: bash scripts\/sbom-per-target\.sh/);
  assert.match(release, /path: target\/release-sboms\/tokenfold-sboms\.tar\.gz/);
  assert.doesNotMatch(release, /path: [^\n]*\*\.cdx\.json/);
  const smoke = job("sbom-smoke");
  assert.match(smoke, /^    timeout-minutes: 10$/m);
  assert.match(smoke, /run: bash scripts\/sbom-per-target\.sh/);
  for (const testScript of ["test_stage_release_assets.py", "test_bundle_release_sboms.py", "test_native_addon_handoff.py"]) {
    assert.ok(smoke.includes(`run: python3 scripts/${testScript}`));
  }
});

test("release publication only sees assets checked by the allowlist", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const catalog = readFileSync(new URL("./stage-release-assets.py", import.meta.url), "utf8");
  const targets = [...catalog.matchAll(/^    "([^"]+)": "[^"]+",$/gm)].map(match => match[1]).sort();
  assert.deepEqual(targets, [...release.matchAll(/^\s+- target: (\S+)$/gm)].map(match => match[1]).sort());
  assert.deepEqual(targets.map(target => target.replace(/-musl$/, "-gnu")).sort(),
    sdkTargets(sdk));
  const publish = release.slice(release.indexOf("\n  publish-github-release:"));
  assert.match(publish, /^          python3 scripts\/stage-release-assets\.py "\$\{GITHUB_REF_NAME#v\}" dist release$/m);
  assert.doesNotMatch(publish, /find dist|merge-multiple: true/);
  assert.ok(publish.indexOf("stage-release-assets.py") < publish.indexOf("uses: softprops/action-gh-release"));
  assert.match(publish, /files: release\/\*/);
});

test("manual release rehearsal executes the verified native installer pair on five hosts", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const smoke = release.split("\n  native-installer-rehearsal:")[1]?.split(/\n  [a-z][a-z0-9-]*:/)[0];
  assert.ok(smoke, "missing manual native installer rehearsal");
  assert.match(smoke, /if: github\.event_name == 'workflow_dispatch'/);
  assert.match(smoke, /needs: \[rehearse-release\]/);
  for (const runner of ["windows-latest", "macos-15-intel", "macos-15", "ubuntu-latest", "ubuntu-24.04-arm"]) {
    assert.ok(smoke.includes(runner), "missing native runner " + runner);
  }
  assert.match(smoke, /name: tokenfold-\$\{\{ matrix\.target \}\}/);
  const pins = [...smoke.matchAll(/previous_sha256: ([a-f0-9]{64})}/g)];
  assert.equal(pins.length, 5);
  assert.equal(new Set(pins.map(pin => pin[1])).size, 5);
  assert.ok(smoke.includes('PREVIOUS_SHA256: ${{ matrix.previous_sha256 }}'));
  assert.ok(smoke.includes('python scripts/smoke-native-install.py artifact "$TARGET"\n'));
  assert.ok(smoke.includes('releases/download/v0.6.2/$asset'));
  assert.ok(smoke.includes('smoke-native-install.py artifact "$TARGET" --previous v0.6.2 "$asset" "$PREVIOUS_SHA256"'));
  const images = [...smoke.matchAll(/appimage: (x86_64|aarch64), prior_image: ([a-f0-9]{64}),/g)];
  assert.deepEqual(images.map(match => match[1]).sort(), ["aarch64", "x86_64"]);
  assert.notEqual(images[0][2], images[1][2]);
  assert.ok(smoke.includes('name: tokenfold-anylinux-${{ matrix.appimage }}'));
  assert.ok(smoke.includes('PRIOR_IMAGE: ${{ matrix.prior_image }}'));
  assert.ok(smoke.includes('bash scripts/smoke-appimage-upgrade.sh "$version" "$PRIOR_IMAGE"'));
  assert.doesNotMatch(smoke, /cargo build|attestations: write|id-token: write|contents: write/);
});

test("native compact image checks are read-only and limited to labeled same-repo drafts", () => {
  const check = job("compact-image");
  assert.match(check, /github\.event_name == 'pull_request' &&\s+github\.event\.pull_request\.draft &&\s+github\.event\.pull_request\.head\.repo\.full_name == github\.repository &&\s+contains\(github\.event\.pull_request\.labels\.\*\.name, 'compact-image-qualification'\)/);
  assert.match(check, /permissions:\s+contents: read\s+needs: test/);
  assert.match(check, /ubuntu-24\.04, arch: amd64[\s\S]*ubuntu-24\.04-arm, arch: arm64/);
  assert.match(check, /cargo build --profile compact-container-rehearsal --locked .*--features tokenfold-core\/compact-tokenizers/);
  assert.match(check, /RUNNER_ENVIRONMENT=github-hosted bash scripts\/smoke-container\.sh/);
  assert.ok(check.includes('TOKENFOLD_BUILD_METADATA: ${{ runner.temp }}/compact-build.json'));
  const smoke = readFileSync(new URL("./smoke-container.sh", import.meta.url), "utf8");
  assert.ok(smoke.includes('output+=(--metadata-file "$TOKENFOLD_BUILD_METADATA")'));
  assert.ok(smoke.includes('python3 - "$TOKENFOLD_BUILD_METADATA" "$image_id"'));
  assert.doesNotMatch(check, /docker push|upload-artifact|: write/);
});

test("compact musl packaging is opt-in for manual rehearsal only", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  assert.match(release, /workflow_dispatch:\n\s+inputs:\n\s+compact_musl:\n\s+description:[^\n]+\n\s+type: boolean\n\s+default: false/);
  const parity = /cargo test --locked -p tokenfold-core --features compact-tokenizers --lib compact_bpe[^\n]*\n +grep -F '::compact_bpes_match_every_pinned_rank_and_special_id \.\.\. ok'/;
  assert.match(job("test"), parity);
  const checks = release.slice(release.indexOf("\n  test:"), release.indexOf("\n  security:"));
  assert.match(checks, /if: github\.event_name == 'workflow_dispatch' && inputs\.compact_musl/);
  assert.match(checks, parity);
  const build = release.slice(release.indexOf("\n  cross-compile:"), release.indexOf("\n  sbom:"));
  assert.match(build, /if: [^\n]*matrix\.cross && github\.event_name == 'workflow_dispatch' && inputs\.compact_musl/);
  assert.match(build, /cross build --profile compact-container-rehearsal --locked[^\n]*-p tokenfold-core -p tokenfold-cli -p tokenfold-proxy --features tokenfold-core\/compact-tokenizers/);
  assert.match(build, /CLI_PROFILE: [^\n]*matrix\.cross && github\.event_name == 'workflow_dispatch' && inputs\.compact_musl && 'compact-container-rehearsal' \|\| 'release'/);
  assert.match(build, /build="target\/\$target\/\$CLI_PROFILE"/);
  const publish = release.slice(release.indexOf("\n  publish-github-release:"));
  assert.doesNotMatch(publish, /compact_musl|compact-tokenizers|compact-container-rehearsal/);
});

test("manual release rehearsal validates native container images without pushing", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const smoke = release.split("\n  container-rehearsal:")[1]?.split(/\n  [a-z][a-z0-9-]*:/)[0];
  assert.ok(smoke, "missing manual container rehearsal");
  assert.match(smoke, /if: github\.event_name == 'workflow_dispatch'/);
  assert.match(smoke, /needs: \[rehearse-release\]/);
  assert.match(smoke, /ubuntu-24\.04-arm/);
  assert.match(smoke, /x86_64-unknown-linux-musl/);
  assert.match(smoke, /aarch64-unknown-linux-musl/);
  assert.match(smoke, /name: tokenfold-\$\{\{ matrix\.target \}\}/);
  assert.ok(smoke.includes('TOKENFOLD_BUILD_METADATA: ${{ runner.temp }}/release-build.json'));
  assert.match(smoke, /prepare-container-context\.py/);
  assert.ok(smoke.includes('test "${{ runner.environment }}" = github-hosted'));
  assert.ok(smoke.includes('RUNNER_ENVIRONMENT=github-hosted bash scripts/smoke-container.sh'));
  assert.doesNotMatch(smoke, /cargo build|docker push|attestations: write|id-token: write|contents: write/);
  const prepare = readFileSync(new URL("./prepare-container-context.py", import.meta.url), "utf8");
  assert.match(prepare, /release\.read_sha256_sidecar/);
  assert.match(prepare, /release\.verify_cli_archive/);
  const runner = readFileSync(new URL("./smoke-container.sh", import.meta.url), "utf8");
  assert.match(runner, /docker run [^\n]*--version[\s\S]*size=\$\(docker image inspect --format '\{\{\.Size\}\}'[^\n]*[\s\S]*test "\$size" -lt 25000000/);
  assert.match(runner, /io\.containerd\.snapshotter\.v1[\s\S]*type=image,compression=zstd,compression-level=15,force-compression=true/);
  assert.match(runner, /docker build --platform/);
  assert.ok(runner.includes('"${output[@]}" "$context"'));
  assert.ok(runner.includes('python3 scripts/smoke_compose.py "$image"'));
  assert.match(runner, /docker stop "\$name"[\s\S]*for binary in tokenfold tokenfold-proxy; do\s+docker cp "\$name:\/usr\/local\/bin\/\$binary" - \| tar -xO \| cmp "\$context\/\$binary" -/);
  assert.ok(runner.includes("TOKENFOLD_IMAGE=$image_id"));
  assert.match(runner, /--healthcheck/);
  assert.ok(runner.includes('"$context/tokenfold" service "$1" --runtime "$runtime"'));
  assert.ok(runner.includes('for runtime in docker podman; do'));
  assert.ok(runner.includes('docker save "$image" | podman --remote=false load'));
  assert.ok(runner.includes('test "$(podman --remote=false image inspect --format \'{{.Id}}\' "$id")" = "$id"'));
  assert.match(runner, /RUNNER_ENVIRONMENT.*github-hosted[\s\S]*service install[\s\S]*service ensure --installed-only[\s\S]*service restart[\s\S]*check_auth[\s\S]*service stop[\s\S]*service uninstall[\s\S]*"\$runtime" volume inspect tokenfold-data/);
  assert.match(runner, /X-TokenFold-Proxy-Token/);
  assert.match(runner, /python3 scripts\/smoke_container_https\.py "\$image"/);
  assert.match(runner, /program_headers=\$\(readelf -l "\$context\/\$binary"\)/);
  assert.doesNotMatch(runner, /readelf -l [^\n]*\|\s*grep/);
  assert.match(runner, /dynamic_section=\$\(readelf -d "\$context\/\$binary"\)/);
  assert.match(runner, /grep -Fq '\(NEEDED\)' <<< "\$dynamic_section"/);
  assert.doesNotMatch(runner, /docker (?:push|login)|cargo build/);
});

test("only new canonical release tags attest all eleven exact staged uploads", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const start = release.indexOf("\n  publish-github-release:");
  const publish = release.slice(start);
  const others = release.slice(0, start);
  assert.match(publish, /^    if: github\.event_name == 'push' && github\.ref_type == 'tag' && github\.event\.created && github\.repository == 'snchimata\/tokenfold'$/m);
  assert.doesNotMatch(others, /actions\/attest@|id-token: write|attestations: write/);
  assert.match(publish, /^    permissions:\n      actions: read\n      contents: write\n      id-token: write\n      attestations: write\n    steps:$/m);
  assert.match(publish, /uses: actions\/checkout@[a-f0-9]{40}[^\n]*\n        with:\n          persist-credentials: false/);
  assert.deepEqual([...publish.matchAll(/uses: ([^@]+)@[a-f0-9]{40}\b/g)].map(m => m[1]),
    ["actions/checkout", "actions/download-artifact", "actions/attest", "softprops/action-gh-release"]);

  const attest = publish.match(/- uses: actions\/attest@[a-f0-9]{40}[^\n]*\n        with:\n          subject-path: \|\n((?: {12}[^\n]+\n)+)(?=      - uses: softprops\/action-gh-release)/);
  const targets = [...release.matchAll(/^\s+- target: (\S+)$/gm)].map(m => m[1]);
  assert.equal(targets.length, 5);
  assert.ok(attest, "the publish step must immediately follow attesting explicit staged paths");
  const images = ["x86_64", "aarch64"].flatMap(arch => {
    const image = `release/tokenfold-\${{ steps.stage.outputs.version }}-anylinux-${arch}.AppImage`;
    return [image, image + ".zsync"];
  });
  assert.deepEqual(attest[1].trim().split(/\n +/).sort(), [
    ...targets.map(target => `release/tokenfold-${target}.tar.gz`), ...images,
    "release/tokenfold-sboms.tar.gz", "release/SHA256SUMS",
  ].sort());
  assert.match(publish, /id: stage\s+shell: bash\s+run: \|\s+set -euo pipefail\s+python3 scripts\/stage-release-assets\.py "\$\{GITHUB_REF_NAME#v\}" dist release\s+printf 'version=%s\\n' "\$\{GITHUB_REF_NAME#v\}" >> "\$GITHUB_OUTPUT"/);
  assert.ok(publish.indexOf("stage-release-assets.py") < attest.index);
  assert.doesNotMatch(publish, /continue-on-error|always\(\)|bundle-path|push-to-registry/);
});

test("existing releases and unproved absence block attestation and upload", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const publish = release.slice(release.indexOf("\n  publish-github-release:"));
  assert.match(publish, /^    concurrency:\n      group: github-release-\$\{\{ github\.ref \}\}\n      cancel-in-progress: false$/m);
  const preflight = publish.match(/- name: Refuse to publish an existing release\n        env:\n          GH_TOKEN: \$\{\{ github\.token \}\}\n        shell: bash\n        run: \|\n((?: {10}[^\n]*\n)+)/);
  assert.ok(preflight, "missing fail-closed release preflight with a step-local token");
  assert.ok(publish.indexOf("stage-release-assets.py") < preflight.index);
  assert.ok(preflight.index < publish.indexOf("actions/attest@"));
  assert.match(preflight[1], /set -euo pipefail\n +: "\$\{GH_TOKEN:\?missing release API token\}"/);
  assert.match(preflight[1], /if ! gh api --hostname github\.com --paginate --slurp "repos\/\$GITHUB_REPOSITORY\/releases\?per_page=100" \|\n +python3 -c/);
  assert.match(preflight[1], /' "\$GITHUB_REF_NAME"; then\n +echo .*\n +exit 1\n +fi/);

  const validator = preflight[1].match(/python3 -c '\n([\s\S]*?)\n {10}' "\$GITHUB_REF_NAME"/)[1].replace(/^ {10}/gm, "");
  for (const [label, body, allowed] of [
    ["no releases", "[[]]", true],
    ["different tag", '[[{"tag_name":"v0.7.0+build-other"}]]', true],
    ["published match", '[[{"tag_name":"v0.7.0+build","draft":false}]]', false],
    ["draft match on later page", '[[],[{"tag_name":"v0.7.0+build","draft":true}]]', false],
    ["missing pages", "[]", false],
    ["invalid shape", '[[{"message":"not found"}]]', false],
    ["malformed JSON", "[[]", false],
  ]) {
    const result = spawnSync(process.platform === "win32" ? "python" : "python3",
      ["-c", validator, "v0.7.0+build"], { input: body, encoding: "utf8", timeout: 5_000 });
    assert.ifError(result.error);
    assert.equal(result.status, allowed ? 0 : 1, `${label}: ${result.stderr}`);
  }
});

test("manual release staging uses the same build artifacts without GitHub write access", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  assert.match(release, /^  workflow_dispatch:$/m);
  assert.match(release, /^permissions:\n  contents: read$/m);
  assert.equal([...release.matchAll(/^\s+contents: write$/gm)].length, 1);
  assert.match(release, /bench-regression:\n +name: bench-regression\n +if: github\.event_name == 'push'/);
  const rehearsal = release.slice(release.indexOf("\n  rehearse-release:"), release.indexOf("\n  publish-github-release:"));
  const publish = release.slice(release.indexOf("\n  publish-github-release:"));
  assert.match(rehearsal, /if: github\.event_name == 'workflow_dispatch'/);
  assert.match(rehearsal, /needs: \[cross-compile, sbom, sdk-artifacts, appimage\]/);
  assert.match(rehearsal, /permissions:\s+contents: read/);
  assert.match(rehearsal, /scripts\/stage-release-assets\.py "\$version" dist release/);
  assert.doesNotMatch(rehearsal, /contents: write|action-gh-release|native-addon-handoff\.py pin/);
  assert.match(publish, /if: github\.event_name == 'push' && github\.ref_type == 'tag'/);
  assert.match(publish, /needs: \[cross-compile, sbom, sdk-artifacts, appimage, bench-regression\]/);
  assert.doesNotMatch(release, /needs: \[lint, test, security, golden-cross-platform, bench-regression/);
});

test("GitHub prereleases stay off the stable AppImage update channel", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const publish = release.slice(release.indexOf("\n  publish-github-release:"));
  assert.match(publish, /prerelease: \$\{\{ steps\.release-channel\.outputs\.prerelease \}\}/);
  const channel = publish.match(/id: release-channel\n +shell: bash\n +run: \|\n((?: {10}[^\n]*\n)+)/)?.[1];
  assert.ok(channel, "missing GitHub release channel step");
  const appimage = readFileSync(new URL("./make-appimage.sh", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const metadataEnd = appimage.indexOf("\nexport OUTPATH=");
  assert.ok(metadataEnd > 0, "missing AppImage metadata boundary");
  const metadata = appimage.slice(0, metadataEnd);
  const bash = process.platform === "win32"
    ? resolve(execFileSync("git", ["--exec-path"], { encoding: "utf8" }).trim(), "../../../bin/bash.exe")
    : "bash";
  const run = (script, ...args) => execFileSync(bash, ["-c", script, "test", ...args], { encoding: "utf8" }).trim();
  for (const [version, pre] of [
    ["0.7.0", false],
    ["0.7.0+build-with-hyphen", false],
    ["0.7.0-alpha.1", true],
    ["0.7.0-beta.1+build", true],
    ["0.7.0-rc.1", true],
  ]) {
    assert.equal(run(
      'set -e; GITHUB_REF_NAME="$1"; GITHUB_OUTPUT=$(mktemp); trap \'rm -f "$GITHUB_OUTPUT"\' EXIT\n' +
      channel + 'cat "$GITHUB_OUTPUT"', `v${version}`), `prerelease=${pre}`);
    const info = run(
      'VERSION="$1"; GITHUB_REPOSITORY=snchimata/tokenfold\n' +
      metadata.replace(/^set -eux$/m, "set -eu").replace(/^ARCH=.*$/m, "ARCH=x86_64") +
      '\nprintf "%s\\n" "$UPINFO"', version);
    assert.equal(info, `gh-releases-zsync|snchimata|tokenfold|${pre ? `v${version}` : "latest"}|*x86_64.AppImage.zsync`);
  }
});

test("npm candidates use next without changing stable publication or native OIDC", () => {
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const publish = workflow.slice(workflow.indexOf("\n  publish-npm:"));
  assert.match(publish, /id-token: write/);
  assert.match(publish, /dist_tag=\(\)\n +case "\$\{VERSION%%\+\*\}" in\n +\*-\*\) dist_tag=\(--tag next\) ;;\n +esac/);
  assert.match(publish, /elif \[\[ "\$name" == @tokenfold\/native-\* \]\]; then\n +env -u NODE_AUTH_TOKEN NPM_CONFIG_USERCONFIG=\/dev\/null npm publish "\$package" --access public --provenance "\$\{dist_tag\[@\]\}"\n +else\n +npm publish "\$package" --access public --provenance "\$\{dist_tag\[@\]\}"/);
});

test("npm packaging uses the pinned release-run addons, never the public copies or a rebuild", () => {
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  const sdk = readFileSync(new URL("../.github/workflows/sdk-artifacts.yml", import.meta.url), "utf8");
  const musl = readFileSync(new URL("../.github/workflows/sdk-musl.yml", import.meta.url), "utf8");
  const receipt = readFileSync(new URL("./native-addon-handoff.py", import.meta.url), "utf8");
  const pack = workflow.slice(workflow.indexOf("\n  npm-pack:"), workflow.indexOf("\n  npm-smoke:"));
  assert.doesNotMatch(workflow, /uses: .*sdk-artifacts\.yml|build:native/);
  assert.match(pack, /ref: \$\{\{ needs\.validate\.outputs\.commit \}\}/);
  assert.match(pack, /native-addon-handoff\.py select .*\$GITHUB_REPOSITORY.*\$VERSION/);
  assert.match(pack, /"\$\(git rev-parse HEAD\)"/);
  assert.match(pack, /artifact-ids: \$\{\{ steps\.release-addons\.outputs\.artifact-ids \}\}/);
  assert.match(pack, /run-id: \$\{\{ steps\.release-addons\.outputs\.run-id \}\}/);
  assert.match(pack, /merge-multiple: false\s+path: target\/release-addons/);
  assert.match(pack, /native-addon-handoff\.py stage "\$VERSION" target\/release-addons target\/npm-tarballs/);
  assert.match(pack, /gh release download "v\$VERSION" .* --pattern "tokenfold-\*-\*\.tar\.gz\*" --pattern SHA256SUMS --dir target\/npm-assets/);
  assert.match(release, /native-addon-handoff\.py pin "\$GITHUB_RUN_ID" release-artifacts\.json/);
  assert.match(release, /native_artifact_retention_days: \$\{\{ github\.event_name == 'push' && 30 \|\| 1 \}\}/);
  assert.match(sdk, /retention-days: \$\{\{ inputs\.native_artifact_retention_days \}\}/);
  assert.match(sdk, /uses: \.\/\.github\/workflows\/sdk-musl\.yml[\s\S]*?native_artifact_retention_days: \$\{\{ inputs\.native_artifact_retention_days \}\}/);
  assert.match(musl, /retention-days: \$\{\{ inputs\.native_artifact_retention_days \}\}/);
  assert.deepEqual([...receipt.matchAll(/^    "sdk-native-([^"]+)": "[^"]+",$/gm)].map(m => m[1]).sort(),
    sdkTargets(sdk + musl));
});

test("musl SDK packages are built and installed separately from the GNU addons", () => {
  const musl = readFileSync(new URL("../.github/workflows/sdk-musl.yml", import.meta.url), "utf8");
  const build = readFileSync(new URL("./build-musl-sdk.sh", import.meta.url), "utf8");
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  assert.match(musl, /target: x86_64-unknown-linux-musl, platform: linux-x64-musl/);
  assert.match(musl, /target: aarch64-unknown-linux-musl, platform: linux-arm64-musl/);
  assert.match(build, /--compatibility musllinux_1_2/);
  assert.match(build, /target-feature=-crt-static/);
  assert.match(musl, /--network none[\s\S]*?smoke-sdk-musl\.py/);
  assert.match(musl, /--network none[\s\S]*?smoke-sdk-musl-node\.sh/);
  assert.match(workflow, /python-musl-wheels:[\s\S]*?build_addons: false/);
  assert.match(workflow, /Install the pinned musl addon and CLI packages on Alpine/);
  assert.match(workflow, /for platform in [^\r\n]*linux-arm64-musl[^\r\n]*linux-x64-musl/);
});

test("installed musl SDKs run their public SDK calls offline on a read-only filesystem", () => {
  const musl = readFileSync(new URL("../.github/workflows/sdk-musl.yml", import.meta.url), "utf8");
  const python = readFileSync(new URL("./smoke-sdk-musl.py", import.meta.url), "utf8");
  const node = readFileSync(new URL("./smoke-sdk-musl-node.sh", import.meta.url), "utf8");
  const containers = musl.replace(/\\\r?\n\s*/g, " ").split(/\r?\n/).filter(line => line.includes("docker run"));
  const runtime = containers.filter(line => line.includes(" --read-only "));
  assert.equal(runtime.length, 2, "expected separate Python and Node read-only execution containers");
  for (const run of runtime) {
    assert.match(run, /--network none --read-only --pull=never/);
    assert.match(run, /--volume "\$installed:\/sdk:ro"/);
    assert.doesNotMatch(run, /:\/io\b|--env| -e |secrets\./);
  }
  const install = containers.filter(line => /\b(?:pip|npm) install\b/.test(line));
  assert.equal(install.length, 2);
  for (const run of install) {
    assert.match(run, /--network none --pull=never/);
    assert.match(run, /--volume "\$installed:\/sdk"/);
  }
  assert.match(install[0], /pip install --no-index --no-deps.*--target \/sdk \/wheel\/\*\.whl/);
  assert.match(install[1], /npm install --offline .*"\/packages\/tokenfold-\$version\.tgz" "\/packages\/\$addon"/);
  assert.match(runtime[0], /python -IB \/smoke\.py \/sdk/);
  assert.match(runtime[1], /sh \/smoke\.sh --installed/);
  assert.ok(musl.includes('native="$installed/node_modules/@tokenfold/native-$NATIVE_PLATFORM/tokenfold.node"'));
  assert.match(musl, /"\/packages\/\$addon"\s+native=.*\s+cmp target\/sdk-musl\/tokenfold\.node "\$native"\s+sha256sum "\$native" "target\/sdk-musl-tarballs\/\$addon"\s+docker run .*--read-only/);
  for (const api of ["prepare", "prepare_request", "wrap"]) assert.match(python, new RegExp(`\\b${api}\\(`));
  for (const api of ["prepare", "prepareRequest"]) assert.match(node, new RegExp(`\\b${api}\\(`));
  assert.match(python, /errno\.EROFS/);
  assert.match(node, /code:\s*'EROFS'/);
});

test("musl prefetch retries pinned pulls without retrying builds or enabling install networking", () => {
  const musl = readFileSync(new URL("../.github/workflows/sdk-musl.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const pull = musl.match(/^      - name: Pull pinned Alpine images\n[\s\S]*?^        run: \|\n([\s\S]*?)(?=^      - )/m);
  assert.ok(pull, "expected a separate image prefetch step");
  assert.ok(pull.index < musl.indexOf("      - name: Build the audited wheel"));
  const bash = process.platform === "win32"
    ? resolve(execFileSync("git", ["--exec-path"], { encoding: "utf8" }).trim(), "../../../bin/bash.exe")
    : "bash";
  const stub = `
    RUST_ALPINE=rust PYTHON_FLOOR_ALPINE=py311 PYTHON_NEWER_ALPINE=py313 NODE_FLOOR_ALPINE=node22 NODE_NEWER_ALPINE=node24
    BUILD_ADDONS=$1 FAIL_PULLS=$2 rust_attempts=0
    timeout() {
      test "$1 $2 $3 $4" = '--kill-after=5s 90s docker pull' || exit 99
      printf '%s\\n' "$5"
      if [ "$5" != rust ]; then return 0; fi
      rust_attempts=$((rust_attempts + 1))
      [ "$rust_attempts" -gt "$FAIL_PULLS" ]
    }
    sleep() { printf 'sleep %s\\n' "$1"; }
  `;
  for (const [addons, failPulls, expectedStatus, expected] of [
    ["false", "2", 0, "rust\nsleep 5\nrust\nsleep 10\nrust\npy311\npy313"],
    ["true", "0", 0, "rust\npy311\npy313\nnode22\nnode24"],
    ["true", "3", 1, "rust\nsleep 5\nrust\nsleep 10\nrust"],
  ]) {
    const check = spawnSync(bash, ["-ec", stub + pull[1], "test", addons, failPulls], { encoding: "utf8", timeout: 5_000 });
    assert.equal(check.error, undefined);
    assert.equal(check.status, expectedStatus, check.stderr);
    assert.equal(check.stdout.trim(), expected);
  }
  assert.equal((musl.match(/^  \w+_ALPINE: .*@sha256:[a-f0-9]{64}$/gm) ?? []).length, 5);
  assert.equal((musl.match(/docker run --rm (?:--network none (?:--read-only )?)?--pull=never\b/g) ?? []).length, 5);
  assert.equal((musl.match(/docker run --rm --network none (?:--read-only )?--pull=never\b/g) ?? []).length, 4);
});

test("registry publishing is opt-in, and qualification still runs the full release-ready gate", () => {
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  assert.match(workflow, /qualification_only:\s+description: [^\r\n]+\s+type: boolean\s+default: true/);
  for (const job of ["publish-crates", "publish-python", "publish-npm"]) {
    const body = workflow.slice(workflow.indexOf(`\n  ${job}:`)).split(/\n  [a-z][\w-]*:/)[1];
    assert.match(body, /if: \$\{\{ !inputs\.qualification_only \}\}/);
  }
  assert.match(workflow, /release-ready:\s+needs: \[validate, python-wheels, python-musl-wheels, python-sdist, runtime-python, npm-smoke\]/);
});

test("PyPI publishes only the qualified distribution set through a dedicated trusted publisher", () => {
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  const ready = workflow.slice(workflow.indexOf("\n  release-ready:"), workflow.indexOf("\n  publish-npm:"));
  const publish = workflow.slice(workflow.indexOf("\n  publish-python:"), workflow.indexOf("\n  npm-pack:"));
  assert.match(ready, /ref: \$\{\{ needs.validate.outputs.commit \}\}/);
  assert.match(ready, /pattern: python-\*\s+path: distributions\s+- run: python3 -I scripts\/stage_python_distributions.py "\$VERSION" distributions staged/);
  assert.match(ready, /python-id: \$\{\{ steps.staged.outputs.artifact-id \}\}/);
  assert.match(ready, /id: staged\s+uses: actions\/upload-artifact@[0-9a-f]{40}[^\n]*\s+with:\s+name: [^\n]+\s+path: staged\/\s+if-no-files-found: error/);
  assert.doesNotMatch(ready, /merge-multiple|id-token: write|qualification_only/);
  assert.match(publish, /needs: \[release-ready, publish-crates\]/);
  assert.match(publish, /environment: pypi\s+permissions:\s+id-token: write/);
  assert.match(publish, /artifact-ids: \$\{\{ needs.release-ready.outputs.python-id \}\}\s+merge-multiple: true\s+path: dist/);
  assert.deepEqual([...publish.matchAll(/pypa\/gh-action-pypi-publish@[a-f0-9]{40}[^\n]*\s+with:\s+packages-dir: dist\/([^/]+)\/\s+attestations: true/g)].map(m => m[1]), ["tokenfold", "tokenfold-select-runtime"]);
  assert.doesNotMatch(publish, /checkout|password:|skip-existing|continue-on-error|secrets\.|pattern:/);
  assert.doesNotMatch(workflow, /PYPI_API_TOKEN/);
});

test("all registry artifacts use one validated release tag commit", () => {
  const workflow = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  assert.equal([...workflow.matchAll(/ref: refs\/tags\/v\$\{\{ inputs\.version \}\}/g)].length, 1);
  assert.match(workflow, /commit: \$\{\{ steps\.source\.outputs\.commit \}\}/);
  assert.match(workflow, /"\$GITHUB_REF" != "refs\/tags\/v\$VERSION"/);
  assert.match(workflow, /git rev-parse "refs\/tags\/v\$VERSION\^\{commit\}"/);
  assert.match(workflow, /git rev-parse "\$GITHUB_SHA\^\{commit\}"/);
  for (const job of ["publish-crates", "python-wheels", "python-musl-wheels", "python-sdist", "runtime-python", "npm-pack"]) {
    const body = workflow.slice(workflow.indexOf(`\n  ${job}:`)).split(/\n  [a-z][\w-]*:/)[1];
    assert.match(body, /needs: .*validate/);
    assert.match(body, /ref: \$\{\{ needs\.validate\.outputs\.commit \}\}/);
  }
});

test("the five release targets build and archive the CLI and proxy together", () => {
  const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
  const build = release.slice(release.indexOf("\n  cross-compile:"), release.indexOf("\n  sbom:"));
  assert.equal([...build.matchAll(/^\s+- target: (\S+)$/gm)].length, 5);
  for (const cmd of ["cargo", "cross"]) assert.ok(build.includes(`${cmd} build --release --locked --target \${{ matrix.target }} -p tokenfold-cli -p tokenfold-proxy`));
  assert.match(build, /cp "\$build\/tokenfold\$ext" "release-assets\/tokenfold-\$target\$ext"/);
  assert.match(build, /\(cd "\$build" && checksum "tokenfold-proxy\$ext"\) > "release-assets\/tokenfold-proxy-\$target\$ext\.sha256"/);
  assert.match(build, /tar -czf "release-assets\/tokenfold-\$target\.tar\.gz" -C "\$build" "tokenfold\$ext" "tokenfold-proxy\$ext"/);
  assert.match(build, /if-no-files-found: error/);
});

test("registry publishing verifies the exact proxy installation and smokes the npm command", () => {
  const publish = readFileSync(new URL("../.github/workflows/publish-packages.yml", import.meta.url), "utf8");
  assert.match(publish, /For versions before 0\.7, dispatch the workflow from the version tag/);
  assert.doesNotMatch(publish, /^\s+default: 0\.6\.2/m);
  assert.match(publish, /cargo package .* -p tokenfold-proxy --locked/);
  assert.match(publish, /cargo publish -p "\$1" --dry-run --locked/);
  assert.match(publish, /publish tokenfold-core\s+publish tokenfold-rag\s+publish tokenfold-adapters[\s\S]*?publish tokenfold-proxy/);
  const crates = publish.slice(publish.indexOf("\n  publish-crates:"), publish.indexOf("\n  python-wheels:"));
  assert.match(crates, /if: \$\{\{ !inputs\.qualification_only \}\}/);
  assert.match(crates, /publish tokenfold-proxy\s+- name: Smoke the proxy from crates\.io\s+timeout-minutes: 15\s+working-directory: \$\{\{ runner\.temp \}\}/);
  assert.match(crates, /cargo install --locked --registry crates-io --version "=\$VERSION" --root "\$install_root" tokenfold-proxy/);
  assert.match(crates, /test "\$\("\$install_root\/bin\/tokenfold-proxy" --version\)" = "tokenfold-proxy \$VERSION"/);
  const smoke = publish.slice(publish.indexOf("      - name: Smoke CLI and TypeScript API"), publish.indexOf("        name: Prove Linux executables are static"));
  assert.match(smoke, /cli_version=\$\(\.\/node_modules\/\.bin\/tokenfold --version\)\s+test "\$cli_version" = "tokenfold \$VERSION"/);
  assert.match(smoke, /proxy_version=\$\(\.\/node_modules\/\.bin\/tokenfold-proxy --version\)\s+test "\$proxy_version" = "tokenfold-proxy \$VERSION"/);
  assert.match(smoke, /\["tokenfold", `@tokenfold\/cli-\$\{platform\}`, `@tokenfold\/native-\$\{platform\}`\]/);
  assert.match(smoke, /assert\.equal\(require\(`\.\/node_modules\/\$\{name\}\/package\.json`\)\.version, process\.env\.VERSION, name\);/);
  assert.match(smoke, /import \{ prepare, restore \} from 'tokenfold'/);
  assert.match(smoke, /parseReport\(JSON\.stringify\(prepared\.receipt\)\)\.schema_version\.startsWith\('2\.'\)/);
  assert.match(smoke, /assert\.rejects\(import\('tokenfold\/cli'\), \{code:'ERR_PACKAGE_PATH_NOT_EXPORTED'\}\)/);
});

test("each AppImage keeps the CLI default, smokes the proxy and checks its embedded update selector", () => {
  const appimage = readFileSync(new URL("../.github/workflows/appimage-build.yml", import.meta.url), "utf8");
  const script = readFileSync(new URL("./make-appimage.sh", import.meta.url), "utf8");
  assert.match(appimage, /- arch: x86_64/);
  assert.match(appimage, /- arch: aarch64/);
  assert.match(appimage, /run: \/bin\/sh \.\/scripts\/make-appimage\.sh/);
  assert.match(appimage, /for f in \*\.AppImage \*\.AppImage\.zsync; do\s+sha256sum "\$f" > "\$f\.sha256"/);
  assert.match(script, /export MAIN_BIN="\/usr\/bin\/tokenfold"/);
  assert.match(script, /cargo build --release --locked -p tokenfold-cli -p tokenfold-proxy/);
  assert.match(script, /install -Dm755 target\/release\/tokenfold-proxy \/usr\/bin\/tokenfold-proxy/);
  assert.match(script, /quick-sharun "\$MAIN_BIN" \/usr\/bin\/tokenfold-proxy/);
  assert.match(script, /version_out=\$\("\$APPIMAGE" --version\)/);
  assert.match(script, /proxy_version=\$\("\$APPIMAGE" tokenfold-proxy --version\)/);
  assert.match(script, /folded=\$\("\$APPIMAGE" compress examples\/toon_metrics\.json --format json --representation folded\b/);
  assert.match(script, /grep -qxF "tokenfold-proxy \$VERSION"/);
  assert.match(script, /pacman -Syu --noconfirm --needed .*\bbinutils\b/);
  assert.match(script, /update_section=\$\(LC_ALL=C readelf --string-dump=\.upd_info "\$APPIMAGE"\)/);
  assert.match(script, /test "\$\(printf .*"\$update_section".*sed .*\)" = "\$UPINFO"/);
});
