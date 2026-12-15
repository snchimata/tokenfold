"""Qualify exact native cases. A successful cargo exit with zero matches is not evidence."""

import argparse
import hashlib
import os
from pathlib import Path
import subprocess

REFUSALS = (
    "a_refused_request_with_a_body_returns_the_refusal_instead_of_resetting",
    "a_full_worker_queue_refuses_a_normal_expect_request_before_continue",
)

PROXY = (
    "ordinary_websocket_offer_gets_the_complete_http_fallback_response",
    "websocket_relay_requires_verified_tls_and_preserves_early_bytes",
    "retrieval_errors_deliver_full_bodies_on_raw_connection_close",
    "observed_blocks_survive_immediate_upstream_close",
    "retrieval_refusal_delivers_the_full_body_after_client_half_close",
    *REFUSALS,
    "launcher_eof_stops_admission_and_drains_or_forces_active_requests",
    "responses_search_folding_is_explicit_lossless_and_prefix_stable",
    "independent_upstream_phase_timeouts_preserve_response_and_measurement_boundaries",
    "upstream_retry_stops_sse_trickle_after_the_shared_deadline",
    "oversized_request_bodies_are_rejected_with_a_reason_before_forwarding",
    "proxy_config_table_env_and_flags_apply_in_precedence_order",
    "stats_separate_admission_and_worker_refusals_from_terminal_rate_limits",
    "dashboard_and_config_are_private_read_only_and_self_contained",
)
if os.name == "posix":
    PROXY += ("unix_signals_stop_admission_and_drain_or_force_active_requests",)

SDK = (
    "close_signal_wins_over_subsequent_session_cancellation_for_queued_work",
    "close_wakes_active_waiters_and_preserves_caller_scratch",
    "concurrent_close_callers_both_observe_reaped_process",
)


def check(command, names, threads=1):
    result = subprocess.run(
        [*command, "--include-ignored", "--exact", f"--test-threads={threads}", "--color", "never", *names],
        stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
    )
    print(result.stdout, flush=True)
    lines = result.stdout.splitlines()
    missing = [name for name in names if f"test {name} ... ok" not in lines]
    if missing:
        print("Failed or missing:", ", ".join(missing), flush=True)
    summary = f"test result: ok. {len(names)} passed; 0 failed; 0 ignored;"
    return result.returncode == 0 and not missing and any(line.startswith(summary) for line in lines)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--release", nargs=2, type=Path, metavar=("HARNESS", "PROXY"))
    args = parser.parse_args()
    if args.release:
        harness, proxy = args.release
        digest = hashlib.sha256(proxy.read_bytes()).digest()
        # Hashing a different distribution file would not qualify Cargo's embedded path.
        os.environ["TOKENFOLD_TEST_DISTRIBUTION_PROXY"] = str(proxy.resolve(strict=True))
        if not check([harness], ["distribution_proxy_matches_embedded_binary_path"]):
            return False
        passed = True
        for name in PROXY:
            passed &= check([harness], [name])
            if hashlib.sha256(proxy.read_bytes()).digest() != digest:
                raise SystemExit("Distribution proxy changed during qualification")
        # Run both refusal paths together as well as separately. No failed run is discarded.
        for _ in range(10):
            passed &= check([harness], REFUSALS, threads=2)
            if hashlib.sha256(proxy.read_bytes()).digest() != digest:
                raise SystemExit("Distribution proxy changed during qualification")
        return passed

    cargo = ["cargo", "test", "--locked", "-j", "1", "-p"]
    proxy_tests = [*cargo, "tokenfold-proxy", "--test", "proxy", "--"]
    transport = check(proxy_tests, PROXY)
    if os.name == "nt":
        # Exercise the debug build under the same concurrency as the Windows release.
        for _ in range(10):
            transport &= check(proxy_tests, REFUSALS, threads=2)
    sdk = check([*cargo, "tokenfold-adapters", "--test", "select_runtime", "--"], SDK)
    return transport and sdk


if __name__ == "__main__":
    raise SystemExit(0 if main() else 1)
