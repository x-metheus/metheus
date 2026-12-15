"""Explicit #526 loopback acceptance. See acceptance.md for the private output contract."""

import argparse
from collections import Counter
from copy import deepcopy
from datetime import date
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

import acceptance_audit
import accounting
import budget
import catalog
import contrasts
import evidence
import inspect_adapter
import metering
import model_profiles
import plan
import report_fixtures
import review
import runner
import study
import study_memory
import study_report
import usage_fixtures
from test_inspect_adapter import mock_log
from workload import file_digest


loopback = unittest.skipUnless(__name__ == "__main__", "explicit loopback acceptance only")


class Acceptance(unittest.TestCase):
    destination = None

    def setUp(self):
        if self.destination:
            self.root = self.destination
        else:
            temporary = tempfile.TemporaryDirectory()
            self.addCleanup(temporary.cleanup)
            self.root = Path(temporary.name)
        self.today = date.today().isoformat()

    def activate(self, name, profile, *, reviews=(), interrupt=False):
        manifest = plan.prepare(profile)
        run = self.root / name
        daemon = runner.default_daemon().resolve()
        upstream = []

        def observe(arrival):
            upstream.append(arrival)
            if interrupt:
                budget.Ledger(run / "study.db", manifest).cancel()

        options = dict(reviews=reviews) if reviews else dict(daemon=daemon, daemon_sha256=file_digest(daemon))
        with patch.object(metering.Meter, "observe_peer", staticmethod(observe)):
            try:
                summary = study.run(manifest, approved=profile, request_sha256=evidence.digest(manifest),
                                    expires_at=int(time.time()) + 1800, out=run, **options)
            except budget.Refused:
                self.assertFalse(upstream)
                raise
            if not summary["complete"]:
                self.assertEqual(study.recover(run), summary)
        evidence.save(self.root / f"{name}-peer.json", upstream)
        self.assertEqual(summary, json.loads((run / "summary.json").read_bytes()))
        state = budget.Ledger(run / "study.db", manifest).snapshot()
        for session in state["sessions"]:
            self.assertEqual(session["cleanup"], "reclaimed")
            self.assertFalse((run / session["home"]).exists())
        attempts = {a["attempt_id"]: a for a in state["attempts"]}
        self.assertCountEqual((p["attempt_id"] for p in upstream), list(attempts))
        self.assertCountEqual(summary["received"], list(attempts))
        self.assertEqual(len(upstream), summary["resources"]["requests"])
        settled = 0
        for arrival in upstream:
            attempt = attempts[arrival["attempt_id"]]
            for field in ("trial_id", "role"):
                self.assertEqual(attempt[field], arrival[field])
            if interrupt or profile["controls"]["fault_script"] == "missing_usage":
                self.assertEqual(attempt["status"], "unresolved")
                self.assertEqual(summary["unresolved_nanos"], attempt["spend_nanos"])
                continue
            self.assertEqual(attempt["status"], "settled")
            price = acceptance_audit.peer_price(arrival)
            self.assertEqual(attempt["charge_nanos"], price)
            settled += price
        self.assertEqual(summary["settled_nanos"], settled)
        planned = [row["trial_id"] for row in manifest["planned"]]
        self.assertEqual([row["trial_id"] for row in summary["rows"]], planned)
        self.assertFalse(summary["missing_attempt_evidence"])
        if reviews:
            # Advisory grading has no study.json snapshot for later session reconciliation.
            evidence.save(run / "acceptance-ledger.json", state)
            self.assertEqual({p["role"] for p in upstream}, {"grader"})
            return run, summary, None
        report = study_report.read(run)
        self.assertEqual(report["manifest"], manifest)
        if name in ("core", "actor", "memory", "language"):
            for population in [report["full"], *(link["matched"] for link in report["comparisons"])]:
                for arm in population.values():
                    metrics = arm["timing"]["metrics"]
                    self.assertGreater(arm["completed"], 0)
                    for key in ("completion", "dispatch"):
                        self.assertEqual(metrics[key]["count"], arm["completed"])
                        self.assertGreater(metrics[key]["p95_ms"], 0)
                    self.assertEqual(metrics["first_feedback"]["count"], 0)
        self.assertEqual(report["study"]["total_nanos"], None if not attempts or summary["unresolved_nanos"] else settled)
        self.assertEqual(report["requests"].keys(), attempts.keys())
        missing = {row["trial_id"] for row in summary["rows"] if row["status"] in ("unavailable", "undispatched")}
        undispatched = missing - summary["unavailable"].keys()
        self.assertCountEqual(summary["missing"], undispatched)
        self.assertCountEqual(summary["missing_assessments"], undispatched)
        self.assertEqual(set(report["samples"]), set(planned))
        for key, sample in report["samples"].items():
            self.assertEqual(sample["trial"] is None, key in missing)
            self.assertEqual(sample["assessment"] is None, key in missing)
            if key in missing:
                self.assertFalse((run / key).exists())
            else:
                _, _, trial, score, events = runner.original_assessment(run / key)
                self.assertEqual((sample["trial"], sample["assessment"], sample["events"]), (trial, score, events))
        coverage = manifest["coverage"]
        core = {row["id"] for row in catalog.inventory() if row["suite"] == "Core"}
        self.assertCountEqual(coverage["excluded_cases"] + list(manifest["cases"]), core)
        self.assertEqual(coverage["excluded_trials"], len(coverage["excluded_cases"]) * len(planned) // len(manifest["cases"]))
        self.assertEqual(coverage["other_suites"], {"Extended": "excluded", "Holdout": "excluded"})
        study_report.write(report, self.root / f"{name}-report")
        return run, summary, report

    @loopback
    def test_bilingual_core(self):
        profile = study.example_profile()
        other = deepcopy(profile["arms"][0])
        other["id"] = "B"
        other["roles"]["main"]["output_tokens"] = 512
        profile["arms"].append(other)
        profile.update(level="L3", mode="controlled", languages=["en", "zh"], repeats=3,
                       counterexample="A second Conversation", differences=["roles.main.output_tokens"])
        preview = plan.prepare(profile)
        self.assertEqual(preview["coverage"]["unavailable_trials"], 414)
        run, summary, report = self.activate("core", preview["profile"])
        self.assertEqual(len(summary["unavailable"]), 414)
        self.assertEqual(summary["missing"], [])
        output = self.root / "core-cli"
        cli = subprocess.run([sys.executable, "-B", study_report.__file__, "--run", run, "--out", output],
                             capture_output=True, text=True, timeout=30)
        self.assertEqual(cli.returncode, 2, cli.stderr)
        self.assertEqual(json.loads((output / "report.json").read_bytes())["full"], report["full"])
        self.assertFalse(summary["complete"])
        self.assertEqual((summary["planned"], summary["observed"]), (432, 18))
        self.assertEqual(len(report["manifest"]["cases"]), 36)
        supported = {("conversation.casual-chat", "en"), ("conversation.expert-advice", "en"),
                     ("conversation.feeling", "zh")}
        for row, result in zip(report["manifest"]["planned"], summary["rows"], strict=True):
            if (row["case_id"], row["language"]) in supported:
                self.assertEqual(result["verdict"], "pass")
            else:
                self.assertEqual(result["status"], "unavailable")
                self.assertEqual(result["reasons"], row["unavailable"])
                self.assertEqual(report["full"][row["arm"]]["excluded"][row["trial_id"]], ", ".join(result["reasons"]))
        link, = report["comparisons"]
        self.assertEqual((link["both_pass"], len(link["omitted"])), (9, 207))
        self.assertEqual(len(summary["received"]), 18)
        preview = study_report.preview_export(run, measured_on=self.today)
        expected = dict(version=1, measured_on=self.today, synthetic=True,
                        method="Full arms, one vote per decisive trial. Repeats count separately.",
                        limitations=["Descriptive only. No claim beyond the tested cases and snapshots.",
                                     "Small arms and all breakdowns withheld. Costs omitted.",
                                     "Incomplete evidence or execution."],
                        arms=[dict(label=f"Arm {i}", cases_with_decisions=3, planned=216, decisive=9, passes=9)
                              for i in (1, 2)])
        self.assertEqual(preview, (json.dumps(expected, indent=2) + "\n").encode())
        with evidence.private_output(self.root / "preview.json") as stream:
            stream.write(preview.decode())

    @loopback
    def test_user_and_refusals(self):
        profile = study.example_profile()
        profile["controls"]["user"] = "model"
        roles = profile["arms"][0]["roles"]
        roles["user"] = dict(roles["main"], recipient="actor")
        profile["recipients"]["actor"] = dict(profile["recipients"]["simulator"], effects=[])
        with self.assertRaises(budget.Refused):
            self.activate("denied", profile)
        self.assertFalse((self.root / "denied").exists())
        profile["recipients"]["actor"]["data"] = ["synthetic-intent"]
        _, summary, report = self.activate("actor", profile)
        self.assertTrue(summary["complete"])
        self.assertCountEqual([a["role"] for a in report["requests"].values()], ["main", "user"])
        user = report["overhead"]["by_role"]["user"]["total_nanos"]
        self.assertEqual(user + report["full"]["A"]["cost"]["total_nanos"], summary["settled_nanos"])
        profile = contrasts.example_profile(study.example_profile(), "tool_visibility")
        _, summary, _ = self.activate("tools", profile)
        self.assertEqual(len(summary["unavailable"]), 6)
        self.assertTrue(all(r["status"] == "unavailable" and r["reasons"] for r in summary["rows"]))
        self.assertFalse(summary["received"])

    @loopback
    def test_stop_and_recover(self):
        for name in ("exhausted", "stall", "missing_usage"):
            with self.subTest(name=name):
                profile = study.example_profile()
                profile["repeats"] = 2
                if name == "exhausted":
                    profile["limits"]["spend_nanos"] = 1
                else:
                    profile["controls"]["fault_script"] = name
                _, summary, report = self.activate(name, profile, interrupt=name == "stall")
                self.assertFalse(summary["complete"] or report["complete"])
                first, second = summary["rows"]
                self.assertEqual(second["status"], "undispatched")
                self.assertEqual(len(summary["received"]), int(name != "exhausted"))
                self.assertEqual(summary["settled_nanos"], 0)
                if name == "exhausted":
                    self.assertEqual(summary["stop"]["reason"], "exhausted")
                else:
                    self.assertGreater(summary["unresolved_nanos"], 0)
                    self.assertEqual(first["verdict"], "canceled" if name == "stall" else "pass")

    @loopback
    def test_grader(self):
        source = self.root / "review"
        review.prepare(source, example="research")
        ballot = review.form(source)
        ballot.update(reviewer="reader-v1", reason="Synthetic calibration", preference="both poor")
        for side in ballot["sides"].values():
            side.update(reason="Synthetic example", references=[side["events"][0]["seq"]])
            side["ratings"] = dict.fromkeys(side["ratings"], "inapplicable")
        review.submit(source, ballot)
        original = review.report(source)
        profile = study.grader_profile([source])
        profile["limits"]["requests"] = 1
        _, summary, _ = self.activate("grader", profile, reviews=[source])
        self.assertFalse(summary["complete"])
        self.assertEqual(summary["stop"]["reason"], "exhausted")
        self.assertEqual(summary["by_language"]["zh"]["preference"], dict(agree=1, disagree=0, abstain=0))
        first, second = summary["rows"][0]["presentations"]
        self.assertEqual(first["judgment"]["normalized"], "both poor")
        self.assertIsNone(second["judgment"])
        self.assertEqual(review.report(source), original)

    @loopback
    def test_memory_workers(self):
        run, summary, report = self.activate("memory", study_memory.example_profile())
        self.assertTrue(summary["complete"])
        self.assertEqual(summary["observed"], 6)
        roles = Counter(a["role"] for a in report["requests"].values())
        self.assertEqual(set(roles), {"main", "observation", "reflection"})
        self.assertEqual(roles["main"], 300)
        for sample in report["samples"].values():
            self.assertEqual(sample["trial"]["counts"], dict(planned=50, committed=50))
        self.assertIsNone(study_report.preview_export(run, measured_on=self.today))

    @loopback
    def test_language_history(self):
        profile = contrasts.example_profile(study.example_profile(), "request_language")
        run, summary, report = self.activate("language", profile)
        self.assertTrue(summary["complete"])
        self.assertEqual((summary["planned"], len(summary["received"])), (9, 27))
        self.assertEqual([c["both_pass"] for c in report["comparisons"]], [3, 3])
        self.assertIsNone(study_report.preview_export(run, measured_on=self.today))
        tariff = usage_fixtures.examples()["two_calls"][0]["tariff"]
        tariff.update(version="double-v1", write_pricing="included", per_million=dict(input="2", read="0", output="8"))
        estimate = accounting.reprice(report, tariff)
        self.assertEqual(estimate["study"]["total_nanos"], 2 * summary["settled_nanos"])
        self.assertEqual(estimate["repricing"]["source_sha256"], evidence.digest(report))
        evidence.save(self.root / "estimate.json", estimate)
        # The only server in this test is the controlled, fixed synthetic peer.
        identity = dict(provider="openai", deployment="loopback", snapshot="synthetic-2026-01-01", role="main")
        meta = dict(version=1, measured_on=self.today, role="main", baseline="language-v1", confidence="synthetic",
                    protocol="controlled-v1", actual=identity, arm="zh", report_sha256=evidence.digest(report))
        entry = model_profiles.observe(report, "zh", meta)
        model_profiles.store(self.root / "history", entry)
        saved, = model_profiles.lookup(self.root / "history", **identity)
        self.assertEqual(saved, entry)
        revised = model_profiles.observe(estimate, "zh", dict(meta, report_sha256=evidence.digest(estimate)))
        self.assertEqual(model_profiles.compare(saved, revised)["core"]["delta_pp"], 0)
        self.assertEqual(revised["source"]["repriced_from_sha256"], saved["source"]["report_sha256"])
        model_profiles.store(self.root / "history", revised)
        drift = model_profiles.signature(saved) | {"snapshot": "synthetic-next"}
        result = model_profiles.reuse(saved, drift, as_of=self.today)
        self.assertEqual(result["status"], "incompatible")
        self.assertIn("snapshot", result["reasons"])
        evidence.save(self.root / "drift.json", result)
        self.assertEqual(study_report.read(run), report)
        # Simulate an Inspect log that claims success but silently drops one sample.
        inputs = json.loads((run / "study.json").read_bytes())["inputs"]
        manifest, scores = inputs["manifest"], inputs["assessments"]
        log = mock_log(manifest, scores)
        self.assertTrue(inspect_adapter.reconcile_log(manifest, log, inputs["trials"], scores)["complete"])
        missing = log["samples"].pop()["id"]
        result = inspect_adapter.reconcile_log(manifest, log, inputs["trials"], scores)
        self.assertFalse(result["complete"])
        self.assertEqual(result["inspect_gaps"], {"missing": [missing]})
        evidence.save(self.root / "missing-sample.json", result)

    def test_saved_prototype(self):
        run = self.root / "prototype"
        run.mkdir(mode=0o700)
        calls = usage_fixtures.report_a() + usage_fixtures.report_b()
        study_report.save_inputs(run, *report_fixtures.population(), calls)
        saved = json.loads((run / "study.json").read_bytes())["inputs"]
        report = study_report.read(run)
        study_report.write(report, self.root / "prototype-report")
        link, = report["comparisons"]
        for arm, full, paired in (("A", (9, 12, 318000000), (8, 11, 290000000)),
                                  ("B", (9, 12, 282000000), (9, 11, 257000000))):
            for population, expected in ((report["full"], full), (link["matched"], paired)):
                row = population[arm]
                self.assertEqual((row["passes"], row["planned"], row["cost"]["total_nanos"]), expected)
        self.assertEqual(report["study"]["total_nanos"], 600000000)
        self.assertEqual((link["wins"], link["losses"], link["ties"]), (3, 2, 6))
        self.assertEqual(link["omitted"][0]["trial_ids"]["B"], "B-3-2")
        self.assertEqual(report["counterexample"], "B-0-1")
        for candidate, change, outcomes in (("B-1-2", 1, ("fail", "pass")), ("B-0-1", -1, ("pass", "fail"))):
            pair, = (p for p in link["pairs"] if p["trial_ids"]["B"] == candidate)
            self.assertEqual(pair["difference"], change)
            for arm, verdict in zip("AB", outcomes, strict=True):
                key = pair["trial_ids"][arm]
                trial, = (t for t in saved["trials"] if t["trial_id"] == key)
                score, = (s for s in saved["assessments"] if s["trial_id"] == key)
                self.assertEqual(report["samples"][key]["assessment"], score)
                self.assertEqual(score["evidence_sha256"], evidence.digest(trial))
                self.assertEqual((score["verdict"], score["rubric"]), (verdict, "synthetic-ff67f057"))
        with self.assertRaises(ValueError):
            accounting.reprice(report, usage_fixtures.examples()["two_calls"][0]["tariff"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path)
    args, tests = parser.parse_known_args()
    if args.out:
        revision = study.revision()
        if subprocess.check_output(["git", "status", "--porcelain"], cwd=Path(__file__).parent):
            parser.error("record acceptance on a clean checkout")
        evidence.check_output(args.out)
        args.out.mkdir(mode=0o700)
        Acceptance.destination = args.out
    result = unittest.main(argv=[sys.argv[0], *tests], verbosity=2, exit=False).result
    if args.out:
        if study.revision() != revision or subprocess.check_output(["git", "status", "--porcelain"], cwd=Path(__file__).parent):
            parser.error("checkout changed during acceptance")
        evidence.save(args.out / "acceptance.json", dict(issue=526, revision=revision, synthetic=True,
                                                         tests=result.testsRun, successful=result.wasSuccessful()))
    sys.exit(not result.wasSuccessful())
