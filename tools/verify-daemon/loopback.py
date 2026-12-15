"""Require a real clean Daemon replay and exercise retry rejection on disposable files."""

import sys
import unittest

from test_verify import VerificationTest


def run(retain=None):
    case = VerificationTest('test_clean_loopback_proof_can_be_reused_only_while_all_evidence_survives')
    case.require_loopback = True
    case.retain = retain
    result = unittest.TextTestRunner(verbosity=2).run(case)
    if result.skipped or result.testsRun != 1 or not result.wasSuccessful():
        raise ValueError('Expected one passing clean loopback test, without skips')


if __name__ == '__main__':
    try:
        run()
    except ValueError as error:
        sys.exit(str(error))
