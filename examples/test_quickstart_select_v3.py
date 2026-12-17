"""Model-free checks for the current quickstart and archived Select v3 example."""
from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import unittest
from unittest.mock import patch


NOTEBOOK = Path(__file__).with_name("quickstart.ipynb")


def archived_select():
    archive = NOTEBOOK.with_name("quickstart-0.6.ipynb")
    cells = json.loads(archive.read_text(encoding="utf-8"))["cells"]
    return next("".join(c["source"]) for c in cells
                if c["cell_type"] == "code" and "RUN_SELECT_V3 =" in "".join(c["source"]))


class SelectV3Notebook(unittest.TestCase):
    def test_contextdoctor_examples_run_offline_in_this_notebook(self):
        notebook = json.loads(NOTEBOOK.read_text(encoding="utf-8"))
        cells = ["".join(c["source"]) for c in notebook["cells"]
                 if c["cell_type"] == "code" and "contextdoctor_report.py" in "".join(c["source"])]
        self.assertEqual(len(cells), 1, "the local notebook must include ContextDoctor")
        output = io.StringIO()
        with redirect_stdout(output):
            exec(cells[0], {"EXAMPLES": NOTEBOOK.parent})
        rows = {r["control"]: r for r in json.loads(output.getvalue())}
        self.assertEqual(rows["identity"]["verdict"], "no_effect")
        self.assertEqual(rows["cheaper_worse"]["verdict"], "regressed")
        self.assertTrue(all(r["p4_status"] == "blocked" and not r["expansion_allowed"] for r in rows.values()))

    def test_archived_select_is_off_by_default(self):
        output = io.StringIO()
        with patch.dict(os.environ, {}, clear=True), redirect_stdout(output):
            exec(archived_select(), {})
        self.assertIn("Select is off", output.getvalue())

    def test_archived_select_requires_an_absolute_approval_path(self):
        env = {"TOKENFOLD_RUN_SELECT": "1", "TOKENFOLD_SELECT_RUNTIME_CONFIG": "relative.json"}
        with patch.dict(os.environ, env, clear=True), self.assertRaisesRegex(ValueError, "absolute"):
            exec(archived_select(), {})


if __name__ == "__main__":
    unittest.main()
