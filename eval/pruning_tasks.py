"""Synthetic downstream tasks for recoverable pruning. No provider or model judge."""

import json


def tasks(verbose=False):
    def case(name, question, rows, expected):
        if verbose:
            for index, row in enumerate(rows):
                row["trace"] = (
                    f"Collector {index % 9} processed entry {index} in partition {index // 8}. "
                    "The collector verified the schema revision, recorded the source timestamp, "
                    "and attached the partition offset before forwarding this entry to storage. "
                    "The archive retains the original payload alongside its normalized fields."
                )
        return name, question, json.dumps({"results": rows}, indent=2), expected

    yield case("log_qa", "How many milliseconds elapsed between checkout-17 start and finish?", [
        {
            "request": f"checkout-{i % 24}",
            "phase": "start" if i < 24 else "finish",
            "time_ms": 1000 + 7 * i + (i % 5) * 3,
            "message": "Gateway received checkout request; queued for payment authorization."
            if i < 24 else "Payment authorized; inventory reserved and confirmation sent.",
        }
        for i in range(48)
    ], "165")

    yield case("test_diagnosis", "Which test still failed on retry?", [
        {
            "test": f"test_checkout_currency_{i % 20}",
            "attempt": 1 + i // 20,
            "status": "failed" if i in (6, 13, 33) else "passed",
            "output": "AssertionError: receipt currency differs from settlement currency"
            if i in (6, 13, 33) else "Receipt matches the expected locale, subtotal and currency.",
        }
        for i in range(40)
    ], "test_checkout_currency_13")

    yield case("patch_localization", "Which file reduced the retry limit?", [
        {
            "file": f"services/worker_{i}/transport.py",
            "diff": "@@ -18,3 +18,3 @@ class Transport:\n     timeout = 30\n"
                    f"-    retries = 4\n+    retries = {2 if i == 23 else 5}\n"
                    "     backoff = 'exponential'",
        }
        for i in range(36)
    ], "services/worker_23/transport.py")

    yield case("tool_calls", "Total amount in cents of executed credits to wallet-3?", [
        {
            "tool": "credit" if i % 2 else "debit",
            "arguments": {"wallet": f"wallet-{i % 7}", "amount_cents": 100 + i},
            "executed": i != 17,
            "memo": f"Settlement batch {i // 7}: reconciliation against the weekly merchant ledger.",
        }
        for i in range(42)
    ], "234")

    yield case("long_retrieval", "Which backup region is assigned to archive-127?", [
        {
            "archive": f"archive-{i}",
            "primary": f"zone-{i % 8}",
            "backup": f"region-{(37 * i + 11) % 223}",
            "notes": f"Snapshot {i} was copied after the nightly consistency check. "
                     "Keep the replica available during maintenance of the primary storage pool. "
                     "Verify the latest manifest before starting a restore and record the "
                     "checksum comparison in the maintenance journal.",
        }
        for i in range(260)
    ], "region-27")


def solve(task_id, parsed_document):
    rows = [row for row in parsed_document["results"] if "$tf_ref" not in row]
    if task_id == "log_qa":
        times = {r["phase"]: r["time_ms"] for r in rows if r["request"] == "checkout-17"}
        return str(times["finish"] - times["start"]) if "finish" in times and "start" in times else None
    if task_id == "test_diagnosis":
        return next((r["test"] for r in rows if r["attempt"] == 2 and r["status"] == "failed"), None)
    if task_id == "patch_localization":
        for row in rows:
            lines = row["diff"].splitlines()
            before, after = (int(line.split("=")[1]) for line in lines if line.startswith(("-", "+")))
            if after < before:
                return row["file"]
        return None
    if task_id == "tool_calls":
        return str(sum(r["arguments"]["amount_cents"] for r in rows
                       if r["executed"] and r["tool"] == "credit" and r["arguments"]["wallet"] == "wallet-3"))
    if task_id == "long_retrieval":
        return next((r["backup"] for r in rows if r["archive"] == "archive-127"), None)
    raise ValueError(task_id)
