import io
import json
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

import status
import verify


class PrProgress(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name).resolve()
        checkout = patch.object(verify, 'ROOT', root)
        checkout.start()
        self.addCleanup(checkout.stop)
        self.directory = root / 'target/verify-pr/abc/001'
        self.directory.mkdir(parents=True)
        self.report = self.directory / 'summary.json'
        self.host = dict(errors=[], info={}, unavailable={})

    def run_plan(self, names, failures=()):
        ran = []

        def check(name, command, directory, **kwargs):
            progress = status.inspect(self.report, 'abc', False)
            self.assertEqual(progress['status'], 'running')
            self.assertEqual(progress['checks'][name]['status'], 'running')
            self.assertEqual(list(progress['checks']), names)
            ran.append(name)
            log = self.directory / f'{name}.log'
            log.write_text('stage log')
            return dict(status='failed' if name in failures else 'passed', log=log.name)

        with patch.object(verify, 'checkout', return_value=('abc', False)), \
             patch.object(verify, 'checks', return_value=[(name, []) for name in names]), \
             patch.object(verify, 'run_check', side_effect=check), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            code = verify.verify(self.directory, 'abc', False, 'pr', host=self.host)
        self.assertFalse(self.report.with_suffix('.tmp').exists())
        return code, ran

    def test_independent_stages_finish_after_failure_and_blocked_dependencies_cannot_pass(self):
        code, ran = self.run_plan(['desktop-install', 'desktop-typecheck', 'test-workspace', 'generated-diff',
                                   'build-eval-daemon', 'eval-offline', 'release-tests'],
                                  ['desktop-install', 'test-workspace', 'build-eval-daemon'])
        self.assertEqual(code, 1)
        self.assertEqual(ran, ['desktop-install', 'test-workspace', 'build-eval-daemon', 'release-tests'])
        snapshot = status.inspect(self.report, 'abc', False)
        self.assertEqual(snapshot['status'], 'failed')
        self.assertTrue(snapshot['checks']['release-tests']['resume_candidate'])
        for name in ('desktop-typecheck', 'generated-diff', 'eval-offline'):
            self.assertEqual(snapshot['checks'][name]['status'], 'blocked')
        self.assertFalse(status.inspect(self.report, 'other', False)['clean_match'])
        self.assertNotIn('resume_candidate', status.inspect(self.report, 'abc', True)['checks']['release-tests'])

    def test_missing_isolation_preserves_portable_work_without_promoting_ci_to_local_proof(self):
        self.host['unavailable']['eval-offline'] = 'requires Linux'
        code, ran = self.run_plan(['build-eval-daemon', 'eval-offline', 'desktop-tests'])
        self.assertEqual((code, ran), (2, ['build-eval-daemon', 'desktop-tests']))
        original = self.report.read_bytes()
        ci = {'headSha': 'abc', 'checkRuns': [{'name': 'eval-offline', 'url': 'https://example.org', 'status': 'success'}]}
        snapshot = status.inspect(self.report, 'abc', False, ci)
        self.assertEqual(snapshot['status'], 'incomplete')
        replay = snapshot['checks']['eval-offline']
        self.assertEqual(replay['status'], 'unavailable')
        self.assertEqual(replay['observations'][0]['status'], 'success')
        self.assertEqual(set(verify.resume_checks(self.report, 'abc', False)), {'desktop-tests'})
        with self.assertRaisesRegex(ValueError, 'same commit'):
            status.inspect(self.report, 'abc', False, dict(ci, headSha='old'))
        self.assertEqual(self.report.read_bytes(), original)

    def test_headless_host_checks_snapshots_and_cannot_reuse_graphical_ci_as_local_evidence(self):
        graphical = 'test-bot-screen-graphical'
        self.host['unavailable'][graphical] = 'missing Xtigervnc'
        code, ran = self.run_plan(['test-workspace', 'generated-diff', graphical])
        self.assertEqual((code, ran), (2, ['test-workspace', 'generated-diff']))
        ci = {'headSha': 'abc', 'checkRuns': [{'name': 'bot-screen-executor', 'status': 'success'}]}
        snapshot = status.inspect(self.report, 'abc', False, ci)
        self.assertEqual(snapshot['status'], 'incomplete')
        self.assertEqual(snapshot['checks'][graphical], {
            'status': 'unavailable', 'reason': 'missing Xtigervnc', 'ci': 'bot-screen-executor',
            'observations': [{'status': 'success', 'url': None}],
        })
        self.assertEqual(set(verify.resume_checks(self.report, 'abc', False)), set(ran))

    def test_hard_error_precedes_cargo_and_no_archive_on_incomplete_host(self):
        for host, flags in [(dict(self.host, errors=['old python']), []),
                            (dict(self.host, unavailable={'eval-offline': 'requires Linux'}), ['--evidence-dir', 'proof']),
                            (dict(self.host, unavailable={'test-bot-screen-graphical': 'missing Xtigervnc'}),
                             ['--evidence-dir', 'proof'])]:
            with patch.object(verify.preflight, 'probe', return_value=host), patch.object(verify.target_lock, 'hold') as hold, \
                 patch.object(sys, 'argv', ['verify.py', 'pr', *flags]), redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                if flags:
                    with self.assertRaises(SystemExit):
                        verify.main()
                else:
                    self.assertEqual(verify.main(), 1)
                hold.assert_not_called()

    def test_interrupted_report_is_not_running_even_if_the_pid_is_alive(self):
        self.run_plan(['eval-check'])
        summary = json.loads(self.report.read_bytes())
        summary.update(status='running', current='eval-check', checks={})
        self.report.write_text(json.dumps(summary))
        snapshot = status.inspect(self.report, 'abc', False)
        self.assertEqual(snapshot['status'], 'interrupted')
        self.assertEqual(snapshot['checks']['eval-check']['status'], 'interrupted')
        summary.update(status='passed')
        self.report.write_text(json.dumps(summary))
        with self.assertRaisesRegex(ValueError, 'Missing'):
            status.inspect(self.report, 'abc', False)

    def test_loopback_is_not_a_full_pr_pass_and_old_runs_do_not_offer_resume(self):
        summary = dict(plan='pr', revision='abc', end_revision='abc', dirty=False, end_dirty=False,
                       status='passed', checks={name: {'status': 'passed'} for name in ('build-eval-daemon', 'eval-offline')})
        self.report.write_text(json.dumps(summary))
        result = status.inspect(self.report, 'abc', False)
        self.assertEqual(result['status'], 'incomplete')
        self.assertEqual(result['checks']['eval-check']['status'], 'not-run')
        self.run_plan(['desktop-tests'])
        newer = self.directory.parent / '002' / 'summary.json'
        newer.parent.mkdir()
        newer.write_bytes(self.report.read_bytes())
        self.assertNotIn('resume_candidate', status.inspect(self.report, 'abc', False)['checks']['desktop-tests'])
        legacy = json.loads(newer.read_bytes())
        del legacy['preflight']
        newer.write_text(json.dumps(legacy))
        with patch.object(verify, 'resume_checks') as resume:
            status.inspect(newer, 'abc', False)
            resume.assert_not_called()

    def test_changed_environment_prevents_resume(self):
        self.run_plan(['desktop-tests'])
        with patch.object(verify, 'checkout', return_value=('abc', False)), \
             patch.object(verify, 'ROOT', self.directory), patch.object(Path, 'glob', return_value=[self.report]), \
             patch.object(verify, 'verify') as execute, redirect_stderr(io.StringIO()) as messages:
            import argparse
            args = argparse.Namespace(plan='pr', resume=True, host=dict(self.host, info={'python': 'changed'}))
            with self.assertRaises(SystemExit):
                verify.execute(argparse.ArgumentParser(), args)
        execute.assert_not_called()
        self.assertIn('environment changed', messages.getvalue())

    def test_legacy_report_with_another_revision_is_visible_but_not_current(self):
        report = self.directory / 'target/verify-pr/old/20261120/summary.json'
        report.parent.mkdir(parents=True)
        report.write_text(json.dumps(dict(plan='pr', revision='old', dirty=False, status='passed', checks={'format': {'status': 'passed'}})))
        with patch.object(verify, 'ROOT', self.directory), patch.object(verify, 'checkout', return_value=('new', False)), \
             patch.object(sys, 'argv', ['status.py', '--json']), redirect_stdout(io.StringIO()) as output:
            self.assertEqual(status.main(), 0)
        self.assertFalse(json.loads(output.getvalue())['clean_match'])
