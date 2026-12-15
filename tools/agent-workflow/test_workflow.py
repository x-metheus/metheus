"""Exercise the public CLI against real Git objects in disposable repositories."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import workflow


SCRIPT = Path(__file__).with_name("workflow.py").resolve()


def row(path, shared=()):
    return {"implementation": [path], "tests": ["test fixture"], "shared": list(shared),
            "conclusion": "Checked caller and assertion"}


class WorkflowTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.directory = self.root / ".git" / "agent-workflow" / "delivery"
        self.git("init", "-q")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "commit.gpgsign", "false")
        self.base = self.commit({"a": "before", "shared": "v1", "test fixture": "checks"})
        self.head = self.commit({"a": "after", "b": "new", "c": "other"})
        self.rows = {"1": row("a", ["shared"]), "2": row("b", ["shared"]), "3": row("c")}

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def commit(self, files):
        for name, contents in files.items():
            (self.root / name).write_text(contents, encoding="utf-8")
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture", "--allow-empty")
        return self.git("rev-parse", "HEAD")

    def cli(self, *args, data=None, error=None, task="delivery", cwd=None):
        payload = data if isinstance(data, str) else json.dumps(data)
        result = subprocess.run([sys.executable, "-B", SCRIPT, task, *args], cwd=cwd or self.root,
                                text=True, input=payload, capture_output=True)
        if error:
            self.assertEqual(result.returncode, 2, result)
            self.assertIn(error, result.stderr)
            self.assertNotIn("Traceback", result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
            return json.loads(result.stdout)

    def start(self):
        self.cli("init", self.base, data={key: f"Requirement {key}" for key in self.rows})

    def report(self, axis, **kwargs):
        return {"base": self.base, "revision": self.head, "reviewer": axis + "-reviewer",
                "report": f"{axis}-{self.head}.md", "status": "clear", "rows": self.rows,
                "reconciliation": "Checked final diff and all callers", **kwargs}

    def test_handoff_survives_new_head_and_keeps_history(self):
        self.start()
        self.cli("update", data={"pending_tasks": ["worker"], "owned_resources": ["test checkout"]})
        self.cli("update", data={"pending_tasks": [], "owner_decisions": ["Keep v1"]})
        self.cli("record", "verification", self.head, "failed", "run1.json")
        self.cli("record", "ci", self.head, "passed")
        for axis in workflow.AXES:
            self.cli("review", axis, data=self.report(axis))
        summary = self.cli("status")
        self.assertEqual(summary["pending_tasks"], [])
        self.assertEqual(summary["owner_decisions"], ["Keep v1"])
        self.assertEqual(summary["owned_resources"], ["test checkout"])
        self.assertFalse(summary["verification"]["stale"])
        new = self.commit({})
        summary = self.cli("status")
        self.assertEqual(summary["head"], new)
        for item in [summary["verification"], summary["ci"], *summary["review"].values()]:
            self.assertTrue(item["stale"])
            self.assertEqual(item["revision"], self.head)
        self.cli("record", "verification", new, "passed", "run2.json")
        self.cli("record", "ci", new, "pending")
        late = self.cli("record", "ci", self.head, "failed")
        self.assertTrue(late["stale"])
        current = self.cli("status")
        self.assertEqual(current["ci"]["status"], "pending")
        self.assertFalse(current["verification"]["stale"])
        runs = [e for e in self.cli("history") if e["kind"] == "verification"]
        self.assertEqual([r["status"] for r in runs], ["failed", "passed"])
        self.assertEqual(self.git("status", "--porcelain"), "")

    def test_each_axis_reconciles_its_own_index_at_final_head(self):
        self.rows.update({str(i): row("c") for i in range(4, 35)})
        self.start()
        self.cli("review", "standards", data=self.report("standards"))
        spec_rows = {**self.rows, "2": row("b")}
        self.cli("review", "spec", data=self.report("spec", rows=spec_rows))
        prior = self.report("standards")["report"]
        self.head = self.commit({"a": "fix", "shared": "v2"})
        plan = self.cli("impact", "standards")
        self.assertEqual(plan["direct"], {"1": ["a"]})
        self.assertEqual(plan["shared"], {"1": ["shared"], "2": ["shared"]})
        self.assertEqual(plan["retrace"], {"1": ["a"], "2": ["b"]})
        self.assertEqual(len(plan["reuse_candidates"]), 32)
        self.assertEqual(self.cli("impact", "spec")["needs_review"], ["1"])
        reuse = plan["reuse_candidates"]
        fresh = {k: self.rows[k] for k in plan["needs_review"]}
        report = self.report("standards", rows=fresh, reuse=reuse, reuse_from=prior)
        self.cli("review", "standards", data={**report, "rows": {"1": fresh["1"]}, "reuse": ["2", *reuse]},
                 error="reuse requires")
        self.cli("review", "standards", data={**report, "reuse_from": "other"}, error="reuse requires")
        self.cli("review", "standards", data=report)
        review = self.cli("status")["review"]
        self.assertEqual(len(review["standards"]["covered"]), 34)
        self.assertFalse(review["standards"]["stale"])
        self.assertTrue(review["spec"]["stale"])
        self.assertEqual(self.cli("history")[-1]["rows"], self.rows)

    def test_target_moves_under_same_head_then_merges_an_unknown_path(self):
        self.git("branch", "target", self.base)
        self.git("checkout", "-q", "target")
        next_base = self.commit({"shared": "v2"})
        upstream = self.commit({"new caller": "use b"})
        self.git("checkout", "-q", "--detach", self.head)
        self.git("merge", "-q", "--no-edit", next_base)
        self.head = self.git("rev-parse", "HEAD")
        self.git("branch", "-f", "target", self.base)
        self.cli("init", "--target", "target", data={key: key for key in self.rows})
        for axis in workflow.AXES:
            self.cli("review", axis, data=self.report(axis))
        self.assertTrue(self.cli("status")["both_reviews_clear"])

        # Moving the base alone removes shared from the PR diff.
        self.git("branch", "-f", "target", upstream)
        status = self.cli("status")
        self.assertEqual(status["base"], next_base)
        self.assertFalse(status["both_reviews_clear"])
        for axis in workflow.AXES:
            self.assertTrue(status["review"][axis]["stale"])
            plan = self.cli("impact", axis)
            self.assertEqual(plan["previous_base"], self.base)
            self.assertEqual(plan["changed"], ["shared"])
            self.assertEqual(plan["needs_review"], ["1", "2"])
            self.cli("review", axis, data=self.report(axis), error="wrong review")
            self.cli("review", axis, data=self.report(
                axis, base=next_base, report=f"next-{axis}.md", reuse_from=plan["previous"],
                reuse=["3"], rows={k: self.rows[k] for k in plan["needs_review"]}))
            self.assertEqual(self.cli("status")["both_reviews_clear"], axis == "spec")

        self.git("merge", "-q", "--no-edit", "target")
        for axis in workflow.AXES:
            plan = self.cli("impact", axis)
            self.assertEqual(plan["base"], upstream)
            self.assertEqual(plan["unclassified"], ["new caller"])
            self.assertEqual(plan["reuse_candidates"], [])

    def test_scoped_findings_require_fresh_rows_even_if_fix_is_elsewhere(self):
        self.start()
        self.cli("review", "standards", data=self.report("standards"))
        self.assertFalse(self.cli("status")["both_reviews_clear"])
        for invalid in ([], ["unknown"], ["1", "1"]):
            self.cli("review", "spec", data=self.report("spec", status="findings", finding_ids=invalid),
                     error="finding_ids")
        self.cli("review", "spec", data=self.report("spec", status="findings", finding_ids=["1"]))
        self.assertFalse(self.cli("status")["both_reviews_clear"])
        self.head = self.commit({"b": "fix"})
        self.assertEqual(self.cli("impact", "standards")["needs_review"], ["2"])
        plan = self.cli("impact", "spec")
        self.assertEqual(plan["needs_review"], ["1", "2"])
        self.cli("review", "spec", data=self.report("spec", rows={"2": self.rows["2"]},
                 reuse=["1", "3"], reuse_from=plan["previous"]), error="reuse requires")
        fresh = {k: self.rows[k] for k in plan["needs_review"]}
        self.cli("review", "spec", data=self.report("spec", rows=fresh, reuse=["3"], reuse_from=plan["previous"]))

    def test_unknown_changes_block_all_reuse_and_incomplete_final_coverage(self):
        self.start()
        self.cli("review", "spec", data=self.report("spec"))
        self.head = self.commit({"new caller": "use b"})
        plan = self.cli("impact", "spec")
        self.assertEqual(plan["unclassified"], ["new caller"])
        self.assertEqual(plan["reuse_candidates"], [])
        self.cli("review", "spec", data=self.report("spec"), error="unclassified final paths")
        self.rows["2"]["implementation"].append("new caller")
        self.cli("review", "spec", data=self.report("spec", status="findings"))
        self.assertEqual(self.cli("impact", "spec")["reuse_candidates"], [])

    def test_tracks_deleted_names_modes_and_committed_blobs_even_from_subdirectory(self):
        self.start()
        self.git("mv", "a", "renamed")
        self.head = self.commit({})
        self.rows["1"]["implementation"].append("renamed")
        nested = self.root / "subdir"
        nested.mkdir()
        (self.root / "renamed").write_text("uncommitted", encoding="utf-8")
        self.cli("review", "spec", data=self.report("spec"), cwd=nested)
        files = self.cli("history")[-1]["files"]
        self.assertIsNone(files["a"]["head"])
        self.assertEqual(files["a"]["base"]["oid"], self.git("rev-parse", f"{self.base}:a"))
        self.assertEqual(files["renamed"]["head"]["oid"], self.git("rev-parse", "HEAD:renamed"))
        self.git("update-index", "--chmod=+x", "b")
        self.git("commit", "-qm", "mode change")
        self.assertEqual(self.cli("impact", "spec")["direct"], {"2": ["b"]})

    def test_refuses_invalid_reports_without_partial_writes(self):
        self.start()
        self.cli("review", "spec", data=self.report("spec"))
        for changes, error in [
            ({"revision": self.base}, "wrong review"), ({"base": "HEAD"}, "wrong review"),
            ({"rows": {}}, "each requirement"), ({"rows": {**self.rows, "4": row("b")}}, "each requirement"),
            ({"rows": {**self.rows, "2": row("absent")}}, "unknown tracked path"),
            ({"rows": {**self.rows, "2": {}}}, "invalid evidence"),
            ({"reconciliation": " "}, "missing review"), ({"reviewer": "spec-reviewer"}, "independent"),
            ({"report": self.report("spec")["report"]}, "independent"),
        ]:
            with self.subTest(changes=changes):
                self.cli("review", "standards", data=self.report("standards", **changes), error=error)
        self.cli("record", "ci", "HEAD", "passed", error="full tested")
        self.cli("record", "verification", self.head, "passed", error="missing verification report")
        self.cli("update", data={"ci": []}, error="invalid task lists")
        self.cli("init", self.base, data={"x": "title"}, error="already exists")
        self.cli("update", data='{"pending_tasks":[],"pending_tasks":[]}', error="duplicate JSON key")
        self.assertEqual(len(self.cli("history")), 2)

    def test_damaged_index_blocks_reuse_but_allows_fresh_review(self):
        self.start()
        self.cli("review", "spec", data=self.report("spec"))
        path = self.directory / "00000001.json"
        damaged = json.loads(path.read_text(encoding="utf-8"))
        damaged["files"]["shared"]["head"]["oid"] = "bad"
        path.write_text(json.dumps(damaged), encoding="utf-8")
        self.head = self.commit({})
        self.cli("impact", "spec", error="inconsistent previous evidence index")
        report = self.report("spec", rows={}, reuse=list(self.rows), reuse_from=damaged["report"])
        self.cli("review", "spec", data=report, error="inconsistent previous evidence index")
        self.cli("review", "spec", data=self.report("spec"))

    def test_private_history_collision_and_gaps(self):
        self.start()
        self.cli("status", task="../escape", error="task slug")
        with self.assertRaisesRegex(ValueError, "concurrent update"):
            workflow.append(self.directory, 0, "update", self.head, {})
        self.assertEqual(len(list(self.directory.iterdir())), 1)
        first = self.directory / "00000000.json"
        if os.name == "posix":
            for path in [self.directory, first]:
                mode = path.stat().st_mode & 0o777
                self.assertFalse(mode & 0o077)
                path.chmod(mode | 0o040)
                self.cli("status", error="not private")
                path.chmod(mode)
            (self.directory.parent / "link").symlink_to(self.directory, target_is_directory=True)
            self.cli("status", task="link", error="unexpected file type")
        first.rename(self.directory / "00000001.json")
        self.cli("status", error="gap in task history")


if __name__ == "__main__":
    unittest.main()
