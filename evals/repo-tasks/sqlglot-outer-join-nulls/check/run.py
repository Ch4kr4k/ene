"""Runs the named tests of the upstream fix's tests/test_optimizer.py."""
import shutil
import sys
import unittest

if __name__ == "__main__":
    shutil.copytree(".eval_check/tests", "tests", dirs_exist_ok=True)
    from tests.test_optimizer import TestOptimizer

    suite = unittest.TestSuite(TestOptimizer(name) for name in sys.argv[1:])
    sys.exit(not unittest.TextTestRunner(verbosity=1).run(suite).wasSuccessful())
