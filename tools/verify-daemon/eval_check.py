"""Require all non-opt-in product tool tests on a fully provisioned Linux host."""

import sys
import unittest


OPTIONAL = {
    'explicit loopback acceptance only',
    'opt-in pinned Inspect environment',
    'opt-in pinned Inspect environment and real Daemon',
}


def complete(result):
    missing = [(test, reason) for test, reason in result.skipped if reason not in OPTIONAL]
    for test, reason in missing:
        print(f'Required evaluation skipped: {test} ({reason})', file=sys.stderr)
    return result.wasSuccessful() and result.testsRun > len(result.skipped) and not missing


if __name__ == '__main__':
    tests = unittest.defaultTestLoader.discover('tools/product-eval')
    sys.exit(0 if complete(unittest.TextTestRunner().run(tests)) else 1)
