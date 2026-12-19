import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import proof


class ProofTest(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'evidence'
        proof.create(self.directory)
        self.log = self.directory / 'stage.log'
        self.log.write_text('original')

    def test_fresh_private_destination_required(self):
        with self.assertRaises(FileExistsError):
            proof.create(self.directory)
        with self.assertRaises(ValueError):
            proof.create(proof.verify.ROOT / 'target' / 'reports')
        self.assertEqual(self.log.read_text(), 'original')

    def test_seal_requires_replay_and_detects_changes_before_replay(self):
        with patch.object(proof, 'audit', return_value={'revision': 'abc'}) as audit:
            digest = proof.seal(self.directory, studies=False)
            if os.name == 'posix':
                for path in (self.directory, self.log, self.directory / 'evidence.json'):
                    self.assertEqual(path.stat().st_mode & 0o277, 0)
            self.assertEqual(proof.check(self.directory, digest), {'revision': 'abc'})
            self.directory.chmod(0o700)
            self.log.chmod(0o600)
            self.assertEqual(audit.call_count, 2)
            with self.assertRaises(ValueError):
                proof.check(self.directory, '0' * 64)
            for value in ['altered', None]:
                if value is None:
                    self.log.unlink()
                else:
                    self.log.write_text(value)
                with self.assertRaises(ValueError):
                    proof.check(self.directory, digest)
            self.assertEqual(audit.call_count, 2)
            self.log.write_text('original')
            audit.return_value = {'revision': 'wrong'}
            with self.assertRaises(ValueError):
                proof.check(self.directory, digest)
            with self.assertRaises(FileExistsError):
                proof.seal(self.directory, studies=False)

    def test_full_archive_requires_graphical_stage_and_rechecks_its_counts(self):
        graphical = 'test-bot-screen-graphical'
        stages = {}
        for name in proof.verify.required_stages('pr'):
            log = self.directory / f'{name}.log'
            if name == 'eval-check':
                log.write_text('Ran 1 test in 0.01s\nOK\n')
            elif name.endswith('-tests'):
                log.write_text('1 pass\n')
            else:
                log.write_text('test result: ok. 1 passed; 0 failed; 0 ignored;\n')
            stages[name] = dict(status='passed', exit_code=0, log=log.name, artifact={})
            if proof.verify.counts_tests(name):
                stages[name].update(proof.verify.log_counts(log, name))
        report = dict(plan='pr', status='passed', revision='abc', end_revision='abc', dirty=False,
                      end_dirty=False, checks=stages)
        summary = self.directory / 'summary.json'
        result = stages.pop(graphical)
        summary.write_text(json.dumps(report))
        with self.assertRaisesRegex(ValueError, 'Missing verification stages.*' + graphical):
            proof.verify_stages(self.directory, 'abc', loopback=False)
        stages[graphical] = result
        summary.write_text(json.dumps(report))
        proof.verify_stages(self.directory, 'abc', loopback=False)
        (self.directory / result['log']).write_text('test result: ok. 0 passed; 0 failed; 0 ignored;\n')
        with self.assertRaisesRegex(ValueError, 'Invalid test counts.*' + graphical):
            proof.verify_stages(self.directory, 'abc', loopback=False)

    def test_refuse_linked_evidence(self):
        try:
            (self.directory / 'alias').symlink_to(self.log)
        except OSError as error:
            self.skipTest(str(error))
        with self.assertRaises(ValueError):
            proof.inventory(self.directory)

    def test_duplicate_trial_or_run_cannot_count_twice(self):
        summary = {'cases': {'one': {'run_id': 'A'}}, 'historical': {}, 'delegation': {}, 'collaboration': {}}
        folder = self.directory / 'one'
        folder.mkdir()
        manifest = folder / 'manifest.json'
        manifest.write_text(json.dumps({'planned': [{'trial_id': 'first'}]}))
        runs, trials = set(), set()
        proof.identities(self.directory, summary, runs, trials)
        duplicate = self.directory / 'cross.collaboration.summary'
        duplicate.mkdir()
        (duplicate / 'manifest.json').write_text(json.dumps({'planned': [{'trial_id': 'first'}]}))
        summary['collaboration']['summary'] = {'run_id': 'C'}
        with self.assertRaisesRegex(ValueError, 'cross.collaboration.summary'):
            proof.identities(self.directory, summary, set(), set())
        summary['collaboration'].clear()
        for run_id, trial_id in [('A', 'different'), ('B', 'first')]:
            summary['cases']['one']['run_id'] = run_id
            manifest.write_text(json.dumps({'planned': [{'trial_id': trial_id}]}))
            with self.assertRaises(ValueError):
                proof.identities(self.directory, summary, runs, trials)
