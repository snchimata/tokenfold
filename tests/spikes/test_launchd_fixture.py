"""Synthetic launchd print records only; no native manager or GUI needed."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch

import launchd_fixture as probe


LABEL = "fixture.label"
PATH = "/private/tmp/job.plist"
SECRET = "private-value-not-for-report"
RECORD = f"""gui/501/{LABEL} = {{
\tpath = {PATH}
\ttype = LaunchAgent
\tstate = running
\tprogram = /bin/sleep
\targuments = {{
\t\t/bin/sleep
\t\t60
\t}}
\tenvironment = {{
\t\tPRIVATE => {SECRET}
\t\tTOKENFOLD_FIXTURE_ID => abc
\t}}
\tdomain = gui/501 [100019]
\tpid = 8888
}}
"""


class LaunchdFixture(unittest.TestCase):
    def test_missing_opt_in_refuses_before_running_launchctl(self):
        with patch.dict("os.environ", {}, clear=True), patch.object(probe, "launchctl") as manager:
            with self.assertRaisesRegex(probe.ProbeError, "runner guard"):
                probe.probe({})
            manager.assert_not_called()

    def test_only_matching_jobs_can_be_started_or_unloaded(self):
        for change in (None, "starting", "stuck", "running", "generation", "override", "replacement"):
            calls = []
            polls = 0
            loaded = None
            running = False

            def manager(action, *args):
                nonlocal loaded, running, polls
                calls.append(action)
                if action == "print-disabled":
                    if loaded and change == "override":
                        return 0, "disabled services = {" + loaded[1]["Label"] + "}"
                    return 0, "disabled services = {}"
                if action == "bootstrap":
                    path = Path(args[1])
                    job = plistlib.loads(path.read_bytes())
                    self.assertEqual(job["ProgramArguments"], ["/bin/sleep", "60" if not loaded else "59"])
                    if loaded:
                        self.assertEqual(loaded[1]["Label"], job["Label"])
                        self.assertNotEqual(loaded[0], path)
                        return 5, SECRET
                    loaded = path, job
                elif action == "print":
                    if not loaded:
                        label = args[0].split("/")[-1]
                        return 113, f'Could not find service "{label}" in domain for user gui: 501'
                    path, job = loaded
                    marker = job["EnvironmentVariables"]["TOKENFOLD_FIXTURE_ID"]
                    record = RECORD.replace(PATH, str(path)).replace(LABEL, job["Label"])
                    if report["stage"] == "started":
                        polls += 1
                        if change == "stuck" or (change == "starting" and polls == 1):
                            record = record.replace("state = running", "state = " + SECRET)
                    if not running:
                        record = record.replace("state = running", "state = not running").replace("\tpid = 8888\n", "")
                    if report["stage"] == "after_conflict" and change == "replacement":
                        copy = path.with_suffix(".copy")
                        copy.write_bytes(path.read_bytes())
                        copy.replace(path)
                    if (change == "running" and running) or (
                            change == "generation" and report["stage"] in ("before_start", "before_bootout")):
                        marker = "foreign"
                    return 0, record.replace("=> abc", "=> " + marker)
                elif action == "kickstart":
                    running = True
                elif action == "bootout":
                    self.assertEqual(args, ("gui/501", str(loaded[0])))
                    loaded = None
                else:
                    self.fail(action)
                return 0, SECRET

            report = {}
            if change == "stuck":
                with patch.object(probe.time, "monotonic", side_effect=[0, 4, 5]), \
                        self.assertRaisesRegex(probe.ProbeError, "^running$"):
                    probe.exercise(report, 501, manager)
                self.assertNotIn("started", report)
                self.assertEqual(calls.count("bootout"), 1)
            elif change and change != "starting":
                reason = {"override": "override", "replacement": "plist identity"}.get(change, "generation")
                with self.assertRaisesRegex(probe.ProbeError, reason):
                    probe.exercise(report, 501, manager)
                self.assertEqual(calls.count("kickstart"), int(change == "running"), change)
                self.assertEqual(polls, int(change == "running"))
                self.assertNotIn("bootout", calls)
            else:
                probe.exercise(report, 501, manager)
                self.assertEqual(polls, 2 if change == "starting" else 1)
                self.assertEqual(report["started"]["state"], "running")
                self.assertEqual(calls.count("bootout"), 1)
                self.assertEqual(report["stage"], "complete")
            self.assertNotIn(SECRET, str(report))

    def test_health_requires_new_proxy_pid(self):
        with patch.object(probe.http.client, "HTTPConnection") as client:
            response = client.return_value.getresponse.return_value
            response.status = 200
            response.read.side_effect = [
                b'{"status":"ok","service":"tokenfold-proxy","pid":42}',
                b'{"status":"ok","service":"tokenfold-proxy","pid":43}',
                b'{"status":"ok","service":"other","pid":44}',
            ]
            deadline = probe.time.monotonic() + 3
            self.assertEqual(probe.healthy_pid(8888, deadline, 42), 43)
            with self.assertRaisesRegex(probe.ProbeError, "health identity"):
                probe.healthy_pid(8888, deadline, 43)

    def test_proxy_requires_matching_health_pid_before_signal_and_removal(self):
        for mismatch in (None, "initial", "recovered"):
            loaded = None
            signals = []
            report = {}

            def manager(action, *args):
                nonlocal loaded
                if action == "print-disabled":
                    return 0, "disabled services = {}"
                if action == "bootstrap":
                    path = Path(args[1])
                    loaded = path, plistlib.loads(path.read_bytes())
                    self.assertEqual(loaded[1]["KeepAlive"], {"SuccessfulExit": False})
                    return 0, ""
                if action == "print":
                    if not loaded:
                        label = args[0].split("/")[-1]
                        return 113, f'Could not find service "{label}" in domain for user gui: 501'
                    path, job = loaded
                    marker = job["EnvironmentVariables"]["TOKENFOLD_FIXTURE_ID"]
                    pid = 8889 if signals else 8888
                    if mismatch == ("recovered" if signals else "initial"):
                        pid += 10
                    raw = RECORD.replace("abc", marker).replace("pid = 8888", f"pid = {pid}")
                    raw = raw.replace(PATH, str(path)).replace(LABEL, job["Label"])
                    raw = raw.replace("/bin/sleep", job["Program"]).replace("\t\t60\n", "".join(
                        f"\t\t{arg}\n" for arg in job["ProgramArguments"][1:]))
                    return 0, raw
                if action == "kill":
                    self.assertEqual(args, ("SIGKILL", "gui/501/" + loaded[1]["Label"]))
                    signals.append(action)
                    return 0, ""
                self.assertEqual(action, "bootout")
                self.assertEqual(args, ("gui/501", str(loaded[0])))
                loaded = None
                return 0, ""

            with tempfile.TemporaryDirectory() as temp, \
                    patch.object(probe, "healthy_pid", side_effect=[8888, 8889]), \
                    patch.object(probe, "listener_closed", side_effect=[False, True]), \
                    patch.object(probe, "console_owner", return_value=501):
                if mismatch:
                    with self.assertRaisesRegex(probe.ProbeError, "health pid"):
                        probe.recovery(report, 501, manager, Path(__file__), Path(temp))
                    self.assertIsNotNone(loaded)
                else:
                    probe.recovery(report, 501, manager, Path(__file__), Path(temp))
                    self.assertIsNone(loaded)
                    self.assertEqual(report["stage"], "complete")
                self.assertEqual(len(signals), int(mismatch != "initial"))
                self.assertNotIn(SECRET, str(report))

    def parse(self, text):
        output = StringIO()
        try:
            with patch("subprocess.Popen", side_effect=AssertionError("unexpected manager call")), \
                    redirect_stdout(output), redirect_stderr(output):
                return probe.sanitize(text, LABEL, PATH, "abc", 501)
        finally:
            self.assertEqual(output.getvalue(), "")

    def test_report_preserves_only_state_and_match_evidence(self):
        for state in ("running", "not running"):
            with self.subTest(state=state):
                text = RECORD.replace("state = running", f"state = {state}")
                if state != "running":
                    text = text.replace("\tpid = 8888\n", "")
                report = self.parse(text)
                self.assertEqual(report, {
                    "target": True, "path": True, "program": True, "arguments": True,
                    "generation": True, "domain": True, "state": state,
                    "pid_present": state == "running",
                })

    def refused(self, text):
        self.assertNotEqual(text, RECORD)
        with self.assertRaises(RuntimeError) as error:
            self.parse(text)
        for private in (SECRET, LABEL, PATH, "8888", "abc"):
            self.assertNotIn(private, str(error.exception))

    def test_stale_foreign_and_unknown_states_are_not_ownership(self):
        for field, replacement in (
            (LABEL, "another.label"),
            (PATH, "/private/tmp/other.plist"),
            ("gui/501 [100019]", "gui/502 [100019]"),
            ("LaunchAgent", "LaunchDaemon"),
            ("program = /bin/sleep", "program = /bin/echo"),
            ("\t\t60\n", "\t\t60\n\t\t1\n"),
            ("=> abc", "=> stale"),
            ("\tenvironment = {", "\tinherited environment = {"),
            ("state = running", "state = unknown"),
            ("state = running", "state = not running"),
            ("pid = 8888", "pid = 0"),
        ):
            with self.subTest(field=field):
                self.refused(RECORD.replace(field, replacement))

    def test_only_exact_missing_job_evidence_counts_as_absent(self):
        missing = f'Could not find service "{LABEL}" in domain for user gui: 501'
        for prefix in ("", "Bad request.\n"):
            self.assertTrue(probe.absent(113, prefix + missing + "\n", LABEL, 501))
        for code, text in (
            (0, missing), (1, missing), (113, ""), (113, "Permission denied"),
            (113, missing.replace(LABEL, "other")), (113, missing.replace("501", "502")),
            (113, missing + "\n" + SECRET),
        ):
            with self.subTest(code=code, text=text):
                self.assertFalse(probe.absent(code, text, LABEL, 501))

    def test_required_fields_must_be_unique(self):
        for line in RECORD.splitlines(keepends=True):
            if line.startswith(("\tpath =", "\ttype =", "\tstate =", "\tprogram =",
                                "\tdomain =", "\tpid =", "\t\tTOKENFOLD_FIXTURE_ID =>")):
                with self.subTest(field=line.strip()):
                    self.refused(RECORD.replace(line, ""))
                    self.refused(RECORD.replace(line, line * 2))
        arguments = "\targuments = {\n\t\t/bin/sleep\n\t\t60\n\t}\n"
        self.refused(RECORD.replace(arguments, ""))
        self.refused(RECORD.replace(arguments, arguments * 2))


if __name__ == "__main__":
    unittest.main()
