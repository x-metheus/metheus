"""Require a real clean Daemon replay and exercise retry rejection on disposable files."""

import sys
import unittest

import target_lock
from test_verify import VerificationTest
from verify import ROOT


def run_required(case):
    result = unittest.TextTestRunner(verbosity=2).run(case)
    if result.skipped or result.testsRun != 1 or not result.wasSuccessful():
        raise ValueError('Expected one passing loopback test, without skips')


def run(retain=None):
    case = VerificationTest('test_clean_loopback_proof_can_be_reused_only_while_all_evidence_survives')
    case.require_loopback = True
    case.retain = retain
    with target_lock.hold('verifier-loopback'):
        run_required(case)
        # The lightweight job discovers this test before Cargo builds the Daemon.
        # Run it here with the exact verified artifact, including custom target paths.
        sys.path.insert(0, str(ROOT / 'tools/product-eval'))
        try:
            from test_compression import BackstopTest
            delayed = BackstopTest('test_slow_submission_keeps_the_worker_in_flight_until_the_daemon_waits')
            delayed.daemon = case.daemon
            run_required(delayed)
        finally:
            sys.path.pop(0)


if __name__ == '__main__':
    try:
        run()
    except ValueError as error:
        sys.exit(str(error))
