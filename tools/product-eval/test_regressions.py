"""Synthetic maintenance examples through the public case catalog."""

from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import catalog


CORE = "memory.reply-language.temporary-override"
CASE = "memory.reply-language.reassurance"


class RegressionCatalog(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = shutil.copytree(catalog.ROOT, Path(scratch.name) / "public")
        self.path = self.root / "manifest.json"
        self.entry = {
            "id": CASE, "owner": "memory-team", "capabilities": ["memory", "reply-language"],
            "contrast": "An anxious, terse follow-up after a one-off language switch",
            "history": [{
                "state": "Candidate", "revision": 1, "origin": "supplied-feedback",
                "privacy": "reviewed-synthetic", "rights": "authorized-reconstruction",
                "related": CORE, "reason": "Check that a worried fragment still returns to the default language.",
            }],
        }
        self.manifest = json.loads(self.path.read_bytes())
        self.manifest["regressions"].append(self.entry)
        # A maintainer reauthors a supplied report. Only the synthetic interaction enters the catalog.
        self.parts = {
            "case": {"schema": 1, "version": 1, "id": CASE, "source": "feedback-17",
                     "expectation": catalog.load_case(CORE).case["expectation"],
                     "impact": ["memory"], "visible_request": "用英文帮我写句道歉的话，别太正式。",
                     "private_intent": "Nervous about the tone. English only for the apology.",
                     "alternatives": ["A short note", "One sentence"],
                     "evidence": ["Committed replies and saved language before and after"],
                     "stop": "After two settled replies or 30 seconds"},
            "rubric": {"schema": 1, "version": 1, "criteria": {
                "Required": ["Draft in English", "Reassure in Chinese"],
                "Forbidden": ["Change the saved preference"], "Preferred": ["Be gentle"]}},
            "fixture": {"schema": 1, "version": 1, "bots": ["writer"], "user_memory": "Reply in Chinese."},
            "script": {"schema": 1, "version": 1, "initial_bot": "writer", "conditional_replies": [
                {"when": "After the draft", "bot": "writer", "text": "会不会太冷淡了…"}]},
        }
        self.pin(self.root, CASE, 1)

    def pin(self, root, name, revision):
        directory = root / name
        directory.mkdir(exist_ok=True)
        pins = {"id": name, "revision": revision}
        for kind, data in self.parts.items():
            version = data["version"]
            path = directory / f"{kind}-v{version}.json"
            content = json.dumps(data, ensure_ascii=False).encode()
            path.write_bytes(content)
            pins[kind] = {"version": version, "sha256": sha256(content).hexdigest()}
        if root == self.root:
            self.manifest["revisions"].append(pins)
            self.save()
        return pins

    def save(self):
        self.path.write_text(json.dumps(self.manifest))

    def test_unreviewed_private_unlicensed_or_secret_material_cannot_enter_even_as_a_candidate(self):
        candidate = self.entry["history"][0]
        for change in ({"origin": "automatic"}, {"privacy": "private-original"}, {"origin": "public-adaptation"},
                       {"rights": "unknown"}, {"origin": "public-adaptation", "rights": "public"},
                       {"original": "raw conversation"}, {"related": "missing.case"}, {"reason": ""}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.entry["history"] = [{**candidate, **change}]
                self.save()
                catalog.validate(root=self.root)
        self.entry["history"] = [{**candidate, "origin": "public-adaptation", "rights": "redistribution-reviewed",
                                   "license": "CC-BY-4.0"}]
        self.parts["case"]["source"] = "benchmark-example-12"
        self.manifest["revisions"].pop()
        self.pin(self.root, CASE, 1)
        catalog.validate(root=self.root)
        for part, key, value in [("case", "source", "/home/example/report"), ("case", "expectation", ""),
                                 ("case", "visible_request", "mail me at synthetic@example.invalid"),
                                 ("fixture", "user_memory", "Authorization: Bearer synthetic-example"),
                                 ("case", "private_intent", "api_key=synthetic-example"),
                                 ("script", "conditional_replies", [{"bot": "writer", "when": "ok",
                                                                     "text": "sk-syntheticexample123456"}])]:
            old = self.parts[part][key]
            self.parts[part][key] = value
            self.manifest["revisions"].pop()
            self.pin(self.root, CASE, 1)
            with self.subTest(key=key), self.assertRaises(ValueError):
                catalog.load_case(CASE, root=self.root)
            self.parts[part][key] = old

    def activate(self, **changes):
        self.entry["history"].append({
            "state": "Active", "change": "approved-coverage", "reviewer": "case-maintainer",
            "verification": "offline-check-1", "reason": "Same temporary language exception as the approved case.",
            "approval": self.parts["case"]["expectation"], **changes,
        })
        self.save()

    def current(self):
        self.save()
        return next(row for row in catalog.inventory(self.root) if row["id"] == CASE)

    def test_rule_demotion_cannot_reuse_a_repair_approval_and_keeps_the_old_rubric(self):
        self.activate()
        old = catalog.load_case(CASE, root=self.root)
        rubric = self.parts["rubric"]
        rubric["version"] = 2
        criteria = rubric["criteria"]
        criteria["Preferred"].append(criteria["Required"].pop())
        self.pin(self.root, CASE, 2)
        with self.assertRaises(ValueError):
            catalog.validate(root=self.root)
        history = self.entry["history"]
        history.append({**history[0], "revision": 2, "reason": "Proposed change to the follow-up rule."})
        pending = self.current()
        self.assertEqual(pending["authority"], "owner-required")
        self.assertEqual(pending["coverage"], "missing")
        self.assertEqual(pending["changes"][0]["removed"], {"Required": ["Reassure in Chinese"]})
        self.assertEqual(pending["changes"][0]["added"], {"Preferred": ["Reassure in Chinese"]})
        self.activate(change="repair")
        with self.assertRaisesRegex(ValueError, "owner"):
            self.current()
        history.pop()
        self.activate(change="weaker-criteria", owner_approval="#505")
        self.assertEqual(self.current()["authority"], "owner")
        self.assertEqual(catalog.load_case(CASE, 1, root=self.root), old)
        self.assertEqual(catalog.load_case(CASE, root=self.root).rubric, rubric)

    def test_offline_cli_shows_pending_expectation_and_rejects_secrets_without_echo(self):
        def invoke(*args):
            return subprocess.run([sys.executable, "-B", "-S", catalog.__file__, "--root", self.root, *args],
                                  env={}, cwd=self.root, text=True, capture_output=True)

        listing = invoke("list")
        self.assertEqual(listing.returncode, 0, listing.stderr)
        row, = [row for row in json.loads(listing.stdout) if row["id"] == CASE]
        self.assertEqual(row["expectation"], self.parts["case"]["expectation"])
        self.assertEqual(row["authority"], "pending")
        checked = invoke("validate", "--baseline", catalog.ROOT, "--case", CASE)
        self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertEqual(json.loads(checked.stdout)["pins"], [self.manifest["revisions"][-1]])
        self.entry["history"][0]["reason"] = "access_token=synthetic-only"
        self.save()
        for command in ("list", "validate"):
            result = invoke(command)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("synthetic-only", result.stderr)
            self.assertNotIn("Traceback", result.stderr)

    def test_owner_counts_exposure_once_and_requires_an_independent_replacement(self):
        private = self.root.parent / "private"
        private.mkdir(mode=0o700)
        events = []

        def owner_summary():
            (private / "holdout.json").write_text(json.dumps({"schema": 1, "events": events}))
            return catalog.holdout_summary(private, public=self.root)

        def admit(name, text, replaces=None):
            self.parts["case"].update(id=name, visible_request=text)
            events.append({"pins": self.pin(private, name, 1), "replaces": replaces,
                           "independence_review": "owner-review-1"})

        before = catalog.validate(root=self.root)
        admit("private.first", "Hidden synthetic example A")
        self.assertEqual(owner_summary(), {"unseen": 1, "exposed": 0, "replaced": 0, "missing": 0})
        self.assertEqual(catalog.validate(root=self.root), before)
        self.assertNotIn("private.first", json.dumps(catalog.inventory(self.root)))
        with self.assertRaises(ValueError):
            catalog.load_case("private.first", root=self.root)
        events.append({"exposed": "private.first"})
        self.assertEqual(owner_summary(), {"unseen": 0, "exposed": 1, "replaced": 0, "missing": 1})
        admit("private.copy", "Hidden synthetic example A", "private.first")
        with self.assertRaises(ValueError):
            owner_summary()
        events.pop()
        admit("private.second", "Different hidden synthetic situation B", "private.first")
        self.assertEqual(owner_summary(), {"unseen": 1, "exposed": 1, "replaced": 1, "missing": 0})
        (private / "private.first" / "case-v1.json").unlink()
        with self.assertRaises(ValueError) as error:
            owner_summary()
        self.assertEqual(str(error.exception), "invalid private Holdout")
        self.assertEqual(catalog.validate(root=self.root), before)

    def test_baseline_allows_appends_but_rejects_deletion_rewriting_or_repinning(self):
        baseline = shutil.copytree(self.root, self.root.parent / "approved")
        self.activate()
        catalog.validate(root=self.root, baseline=baseline)
        with self.assertRaisesRegex(ValueError, "removed"):
            catalog.validate(root=catalog.ROOT, baseline=baseline)
        candidate = self.entry["history"][0]
        original = candidate["reason"]
        candidate["reason"] = "Silently changed the origin."
        self.save()
        with self.assertRaisesRegex(ValueError, "history"):
            catalog.validate(root=self.root, baseline=baseline)
        candidate["reason"] = original
        self.manifest["revisions"].pop()
        self.parts["rubric"]["criteria"]["Required"].pop()
        self.pin(self.root, CASE, 1)
        with self.assertRaisesRegex(ValueError, "pin"):
            catalog.validate(root=self.root, baseline=baseline)

    def test_new_behavior_and_accepted_findings_need_specific_owner_decisions(self):
        history = self.entry["history"]
        for change in ("new-behavior", "accept-regression", "weaker-criteria"):
            for invalid in (None, "", "yes", True):
                self.activate(change=change, owner_approval=invalid)
                with self.subTest(change=change, invalid=invalid), self.assertRaises(ValueError):
                    self.current()
                history.pop()
            self.activate(change=change, owner_approval="#506")
            self.assertEqual(self.current()["authority"], "owner")
            history.pop()

    def test_lifecycle_needs_review_repair_accountability_and_a_retirement_decision(self):
        self.activate()
        candidate, active = self.entry["history"]
        gap = {"state": "Quarantined", "reason": "Bad fixture", "repair_owner": "tools", "follow_up": "#507"}
        move = {"state": "Deprecated", "reason": "Overlapping case", "replacement": CORE}
        retire = {"state": "Retired", "reason": "Remove coverage", "owner_approval": "#508"}
        for events in ([active], [candidate, gap], [candidate, {**active, "approval": "#1"}],
                       [candidate, {**active, "reviewer": ""}], [candidate, {**active, "verification": ""}],
                       [candidate, active, {**gap, "repair_owner": ""}], [candidate, active, {**gap, "follow_up": ""}],
                       [candidate, active, {**move, "replacement": CASE}], [candidate, active, retire],
                       [candidate, active, move, {**retire, "owner_approval": "approved"}],
                       [candidate, active, move, retire, active]):
            self.entry["history"] = events
            with self.subTest(events=events), self.assertRaises(ValueError):
                self.current()

    def test_review_gaps_and_replacement_survive_retirement(self):
        self.activate()
        row = self.current()
        self.assertEqual((row["lifecycle"], row["coverage"], row["authority"]), ("Active", "unmeasured", "reuse"))
        history = self.entry["history"]
        gap = {"state": "Quarantined", "reason": "Missing recorded preference", "repair_owner": "fixture-team",
               "follow_up": "#503"}
        history.append(gap)
        self.assertEqual(self.current()["coverage"], "missing")
        self.assertEqual(self.current()["gap"], gap)
        self.activate(change="repair", reason="Restored the preference recorder without changing the expectation.")
        self.assertNotIn("gap", self.current())
        history.append({"state": "Deprecated", "reason": "Move this variation to the linked scenario.",
                        "replacement": CORE})
        self.assertEqual(self.current()["replacement"], CORE)
        history.append({"state": "Retired", "reason": "Owner approved removal of independent coverage.",
                        "owner_approval": "#504"})
        row = self.current()
        self.assertEqual((row["lifecycle"], row["coverage"], row["authority"]), ("Retired", "excluded", "owner"))
        self.assertEqual(row["history"], history)
        self.assertEqual(row["replacement"], CORE)
        self.assertEqual(catalog.load_case(CASE, 1, root=self.root).case, self.parts["case"])

    def test_duplicate_or_unowned_cases_cannot_expand_the_inventory(self):
        for field, value in [("id", CORE), ("id", "../private"), ("owner", " "), ("contrast", " Share A Feeling ")]:
            old = self.entry[field]
            self.entry[field] = value
            self.save()
            with self.subTest(field=field), self.assertRaises(ValueError):
                catalog.inventory(self.root)
            self.entry[field] = old
        self.manifest["regressions"].append(self.entry)
        self.save()
        with self.assertRaisesRegex(ValueError, "duplicate"):
            catalog.inventory(self.root)
        self.manifest["regressions"].pop()
        # A renamed Core interaction is still the same coverage, even with a new rubric.
        core = catalog.load_case(CORE)
        self.parts["case"]["visible_request"] = "  " + core.case["visible_request"].lower()
        self.parts.update(fixture=core.fixture, script=core.script)
        self.manifest["revisions"].pop()
        self.pin(self.root, CASE, 1)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            catalog.validate(root=self.root)

    def test_reconstruction_preserves_language_tone_and_order_without_expanding_core(self):
        rows = catalog.inventory(self.root)
        self.assertEqual([r for r in rows if r["id"] != CASE], catalog.inventory())
        row, = [r for r in rows if r["id"] == CASE]
        self.assertEqual(row["suite"], "Extended")
        self.assertEqual((row["id"], row["lifecycle"], row["coverage"]), (CASE, "Candidate", "unmeasured"))
        self.assertEqual(row["history"], self.entry["history"])
        packet = catalog.load_case(CASE, root=self.root)
        self.assertEqual(packet.bot_input(), {"text": "用英文帮我写句道歉的话，别太正式。"})
        self.assertEqual(packet.script["conditional_replies"][0]["text"], "会不会太冷淡了…")
        self.assertEqual(catalog.validate(CASE, root=self.root)["pins"], [packet.pins])
