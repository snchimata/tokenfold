"""Require exact installed Python SDK close passes, not a green suite with skips."""

import sys
from xml.etree import ElementTree

required = (
    "test_queue_timeout_and_close_wake_waiters[queue_timeout]",
    "test_queue_timeout_and_close_wake_waiters[close]",
    "test_count_accessor_cancellation_prevents_callback_start[close]",
    "test_cancelled_count_handoff_never_starts_async_custom_callback[client_close]",
)
cases = ElementTree.parse(sys.argv[1]).findall(".//testcase[@classname='python-tests.test_sdk_fit']")
for name in required:
    matches = [case for case in cases if case.get("name") == name]
    if len(matches) != 1 or any(matches[0].find(tag) is not None for tag in ("skipped", "failure", "error")):
        raise SystemExit(f"Expected one passing SDK case: {name}")
    print(f"Passed installed SDK case: {name}")
