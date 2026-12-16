"""Public authoring interfaces for the offline Core catalog."""

from hashlib import sha256
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import catalog


HERE = Path(__file__).resolve().parent
WORKED = "memory.reply-language.temporary-override"


class CoreCatalog(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = shutil.copytree(HERE / "catalog", Path(scratch.name) / "catalog")

    def test_standalone_authoring_needs_only_python_and_public_files(self):
        def invoke(*args):
            return subprocess.run(
                [sys.executable, "-B", "-S", HERE / "catalog.py", "--root", self.root, *args],
                env={}, cwd=self.root, text=True, capture_output=True,
            )

        listing = invoke("list")
        self.assertEqual(listing.returncode, 0, listing.stderr)
        self.assertEqual(json.loads(listing.stdout), catalog.inventory())
        checked = invoke("validate")
        self.assertEqual(checked.returncode, 0, checked.stderr)
        summary = json.loads(checked.stdout)
        defined = {row["id"] for row in json.loads(listing.stdout) if row["revision"]}
        self.assertTrue({WORKED, "conversation.casual-chat", "conversation.feeling",
                         "conversation.expert-advice"} <= defined)
        self.assertEqual(summary["counts"]["inventory"], len(catalog.inventory()))
        self.assertEqual(summary["counts"]["defined"], len(defined))
        self.assertEqual(summary["counts"]["evidenced"], 0)
        registered = catalog.executors()
        for name, revision in registered:
            self.assertEqual(catalog.load_case(name, revision).pins["revision"], revision)
        latest = {(row["id"], row["revision"]) for row in json.loads(listing.stdout)}
        self.assertEqual(summary["counts"]["executable"], len(latest.intersection(registered)))
        self.assertTrue({("conversation.casual-chat", 2), ("conversation.feeling", 1),
                         ("conversation.expert-advice", 1)} <= registered.keys())
        self.assertCountEqual(summary["pins"], [catalog.load_case(name).pins for name in defined])
        earlier = invoke("validate", "--case", WORKED, "--revision", "1")
        self.assertEqual(earlier.returncode, 0, earlier.stderr)
        self.assertEqual(json.loads(earlier.stdout)["pins"], [catalog.load_case(WORKED, 1).pins])
        self.assertNotEqual(invoke("validate", "--case", "unknown.case").returncode, 0)
        feeling = catalog.load_case("conversation.feeling")
        self.assertIsNone(feeling.fixture["user_memory"])
        self.assertEqual(feeling.script["conditional_replies"], [])
        self.assertEqual(feeling.bot_input(), {"text": "今天真的好累"})
        (self.root / WORKED / "fixture-v1.json").write_text("private synthetic value")
        rejected = invoke("validate")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(rejected.stdout, "")
        self.assertIn("digest", rejected.stderr)
        self.assertNotIn("private synthetic value", rejected.stderr)
        self.assertNotIn("Traceback", rejected.stderr)

    def test_approved_tea_revision_does_not_authorize_other_rubric_changes(self):
        folder = self.root / "memory.irrelevant"
        history = folder / "revisions.json"
        versions = json.loads(history.read_bytes())
        revision = versions["revisions"].pop()
        history.write_text(json.dumps(versions))
        catalog.validate(baseline=self.root)
        candidate = shutil.copytree(catalog.ROOT, self.root.parent / "candidate")
        rubric = candidate / folder.name / "rubric-v2.json"
        data = json.loads(rubric.read_bytes())
        data["criteria"]["Forbidden"].pop()
        rubric.write_text(json.dumps(data))
        revision["rubric"]["sha256"] = sha256(rubric.read_bytes()).hexdigest()
        versions["revisions"].append(revision)
        (rubric.parent / history.name).write_text(json.dumps(versions))
        with self.assertRaisesRegex(ValueError, "owner review"):
            catalog.validate(root=candidate, baseline=self.root)

    def test_core_only_revision_cannot_reuse_another_cases_interaction(self):
        folder = self.root / "conversation.expert-advice"
        path = folder / "revisions.json"
        history = json.loads(path.read_bytes())
        revision = dict(history["revisions"][0], revision=2)
        history["revisions"].append(revision)
        path.write_text(json.dumps(history))
        catalog.validate(root=self.root, baseline=catalog.ROOT)
        other = catalog.load_case("conversation.casual-chat")
        case = json.loads((folder / "case-v1.json").read_bytes())
        case["visible_request"] = other.case["visible_request"]
        for kind, data in [("case", case), ("script", other.script), ("fixture", other.fixture)]:
            content = json.dumps(dict(data, version=2)).encode()
            (folder / f"{kind}-v2.json").write_bytes(content)
            revision[kind] = dict(version=2, sha256=sha256(content).hexdigest())
        path.write_text(json.dumps(history))
        with self.assertRaisesRegex(ValueError, "duplicate interaction"):
            catalog.validate(root=self.root, baseline=catalog.ROOT)

    def test_per_case_history_must_belong_to_the_inventory_row_and_match_the_script(self):
        folder = self.root / "conversation.feeling"
        path = folder / "revisions.json"
        original = path.read_bytes()
        for key, value in [("id", "conversation.casual-chat"), ("revision", 2), ("schema", 2)]:
            data = json.loads(original)
            target = data if key == "schema" else data["revisions"][0]
            target[key] = value
            path.write_text(json.dumps(data))
            with self.subTest(key=key), self.assertRaises(ValueError):
                catalog.validate(root=self.root)
        path.write_bytes(original)
        script = folder / "script-v1.json"
        script.write_bytes(script.read_bytes() + b" ")
        with self.assertRaisesRegex(ValueError, "digest"):
            catalog.validate(root=self.root)

    def test_repinning_does_not_make_invalid_content_a_worked_case(self):
        for kind, field, value in [
            ("case", "schema", 2), ("case", "version", 2), ("case", "id", "conversation.feeling"),
            ("case", "visible_request", {"text": "request", "private": "answer"}),
            ("case", "source", ""), ("case", "expectation", ""), ("case", "private_intent", " "),
            ("case", "alternatives", []), ("case", "evidence", [None]), ("case", "stop", ""),
            ("rubric", "criteria", {"Required": ["check"]}), ("rubric", "version", True),
            ("fixture", "bots", ["writer", "writer"]), ("script", "initial_bot", "unknown"),
            ("script", "conditional_replies", [{"when": "asked", "text": "ok", "bot": "unknown"}]),
            ("script", "conditional_replies", [{"when": "", "text": "ok", "bot": "reader"}]),
        ]:
            with self.subTest(kind=kind, field=field, value=value):
                manifest = json.loads((HERE / "catalog/manifest.json").read_bytes())
                path = self.root / WORKED / f"{kind}-v1.json"
                original = path.read_bytes()
                data = json.loads(original)
                data[field] = value
                path.write_text(json.dumps(data))
                for pins in manifest["revisions"]:
                    if pins[kind]["version"] == 1:
                        pins[kind]["sha256"] = sha256(path.read_bytes()).hexdigest()
                (self.root / "manifest.json").write_text(json.dumps(manifest))
                with self.assertRaises(ValueError):
                    catalog.load_case(WORKED, root=self.root)
                path.write_bytes(original)

    def test_manifest_cannot_rebind_identity_drop_history_or_disable_a_pin(self):
        path = self.root / "manifest.json"
        original = path.read_bytes()
        for key, value in [("schema", 1), ("schema", True), ("core_sha256", None), ("revisions", []),
                           ("revision", 1), ("revision", 5), ("revision", True), ("id", "unknown.case"),
                           ("case", {}), ("version", True), ("sha256", None)]:
            with self.subTest(key=key, value=value):
                manifest = json.loads(original)
                latest = manifest["revisions"][-1]
                target = manifest if key in manifest else latest if key in latest else latest["case"]
                target[key] = value
                path.write_text(json.dumps(manifest))
                with self.assertRaises(ValueError):
                    catalog.inventory(self.root)
        path.write_bytes(original.replace(b'"schema": 2', b'"schema": 1, "schema": 2'))
        with self.assertRaises(ValueError):
            catalog.inventory(self.root)

    def test_references_cannot_follow_a_link_outside_the_public_catalog(self):
        folder = self.root / WORKED
        outside = folder.rename(self.root.parent / "other")
        try:
            folder.symlink_to(outside, target_is_directory=True)
        except OSError as error:
            self.skipTest(f"directory links unavailable: {error}")
        with self.assertRaisesRegex(ValueError, "link"):
            catalog.load_case(WORKED, root=self.root)

    def test_missing_or_changed_pinned_inputs_including_history_block_loading(self):
        for path in [self.root / "core.json", *(self.root / WORKED).glob("*.json")]:
            original = path.read_bytes()
            with self.subTest(path=path.name):
                path.write_bytes(original + b" ")
                with self.assertRaisesRegex(ValueError, "digest"):
                    catalog.load_case(WORKED, root=self.root)
                path.unlink()
                with self.assertRaisesRegex(ValueError, "missing"):
                    catalog.load_case(WORKED, root=self.root)
                path.write_bytes(original)

    def test_rubric_revision_keeps_prior_definition_readable_and_other_inputs_fixed(self):
        current = catalog.load_case(WORKED, revision=2)
        previous = catalog.load_case(WORKED, revision=1)
        self.assertEqual(current.pins["revision"], 2)
        self.assertEqual(previous.rubric["version"], 1)
        self.assertEqual(current.rubric["version"], 2)
        self.assertNotEqual(previous.pins["rubric"]["sha256"], current.pins["rubric"]["sha256"])
        self.assertEqual(previous.rubric["criteria"]["Forbidden"], current.rubric["criteria"]["Forbidden"])
        self.assertNotEqual(previous.rubric["criteria"]["Preferred"], current.rubric["criteria"]["Preferred"])
        for kind in ("case", "fixture", "script"):
            self.assertEqual(previous.pins[kind], current.pins[kind])
        updated = catalog.load_case(WORKED)
        self.assertEqual(updated.pins["revision"], 3)
        for kind in ("case", "rubric", "fixture"):
            self.assertEqual(updated.pins[kind], current.pins[kind])
        self.assertNotEqual(updated.pins["script"], current.pins["script"])
        with self.assertRaises(ValueError):
            catalog.load_case(WORKED, revision=4)

    def test_only_the_visible_request_is_prepared_for_the_bot(self):
        worked = catalog.load_case(WORKED)
        self.assertEqual(worked.bot_input(), {"text": "Write a short invitation in English to our Friday picnic."})
        self.assertIn("Chinese", worked.case["private_intent"])
        self.assertGreaterEqual(len(worked.case["alternatives"]), 2)
        self.assertEqual(worked.fixture["user_memory"], "Reply in Chinese by default.")
        follow_up = worked.script["conditional_replies"][0]
        self.assertEqual(follow_up["text"], "What do you think of it?")
        self.assertTrue(follow_up["when"])
        self.assertEqual(set(worked.rubric["criteria"]), {"Required", "Forbidden", "Preferred"})
        self.assertTrue(worked.case["evidence"] and worked.case["stop"])

    def test_duplicate_or_incomplete_contrasts_cannot_count_as_core(self):
        path = self.root / "core.json"
        for field, value in [("id", "conversation.feeling"), ("contrast", "Share a feeling"),
                             ("capabilities", []), ("id", "../unknown"), ("language", "en")]:
            with self.subTest(field=field):
                core = json.loads((HERE / "catalog/core.json").read_bytes())
                core["groups"]["Conversation"][0][field] = value
                path.write_text(json.dumps(core))
                manifest_path = self.root / "manifest.json"
                manifest = json.loads(manifest_path.read_bytes())
                manifest["core_sha256"] = sha256(path.read_bytes()).hexdigest()
                manifest_path.write_text(json.dumps(manifest))
                with self.assertRaises(ValueError):
                    catalog.inventory(self.root)

    def test_inventory_matches_each_approved_contrast_once(self):
        spec = (HERE.parents[1] / "docs/specs/product-behavior-evaluations.md").read_text(encoding="utf-8")
        table = spec.split("| Group | A | B | C |\n")[1].split("\n\n")[0]
        approved = []
        for line in table.splitlines()[1:]:
            group, *contrasts = line.strip("| ").split(" | ")
            approved.extend((group, contrast) for contrast in contrasts)

        rows = [row for row in catalog.inventory() if row["suite"] == "Core"]
        self.assertCountEqual([(row["group"], row["contrast"]) for row in rows], approved)
        self.assertEqual(len({row["id"] for row in rows}), 36)
        self.assertIn(WORKED, {row["id"] for row in rows})
        for row in rows:
            self.assertEqual(row["suite"], "Core")
            self.assertEqual(row["lifecycle"], "Candidate")
            self.assertTrue(row["owner"] and row["source"] and row["capabilities"])
            self.assertEqual(row["coverage"], "unmeasured")
