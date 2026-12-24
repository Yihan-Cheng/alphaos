"""Regression checks for the December 23 paired estimate. Run from repository root."""
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from automation.eval_official import parse_serial
from automation.score_pair import estimate


class PairTest(unittest.TestCase):
    def result(self, arch):
        groups = {}
        for suite in ('basic', 'busybox', 'cyclictest', 'iozone', 'iperf', 'libcbench',
                      'libctest', 'lmbench', 'ltp', 'lua', 'netperf'):
            for libc in ('musl', 'glibc'):
                raw = {'ltp': 5500, 'libctest': 215}.get(suite, 0)
                groups[f'{suite}-{libc}'] = dict(started=True, ended=True, raw_score=raw)
        return dict(architecture=arch, judge_revision='test', qemu_version='10.0.2',
                    kernel_sha256=arch, container_digest='test', icount_shift=3,
                    clean_shutdown=True, runner_ok=True, qemu_exit_code=0,
                    status='EXECUTED', groups=groups)

    def test_ltp_cap_and_unscored_libc(self):
        rv, la = self.result('riscv64'), self.result('loongarch64')
        pair = estimate(rv, la)
        self.assertEqual(pair['estimate'], 1430)
        self.assertIsNone(pair['platform_score'])
        self.assertNotIn('libctest-glibc', pair['groups'])

    def test_reject_incomplete_and_mixed_runs(self):
        rv, la = self.result('riscv64'), self.result('loongarch64')
        for change in (dict(icount_shift=None), dict(architecture='riscv64'),
                       dict(source_sha256='other'),
                       dict(status='PARTIAL_TIMEOUT'), dict(runner_errors=['watchdog']),
                       dict(kernel_panic=True), dict(clean_shutdown=False), dict(runner_ok=False)):
            with self.assertRaises(ValueError):
                estimate(rv, dict(la, **change))
        la['groups']['iozone-musl']['ended'] = False
        with self.assertRaises(ValueError):
            estimate(rv, la)

    def test_child_error_is_visible_even_with_valid_timings(self):
        rv, la = self.result('riscv64'), self.result('loongarch64')
        with TemporaryDirectory() as tmp:
            judges = Path(tmp)
            (judges / 'judge_lmbench-musl.py').write_text(
                """print('[{"name":"fork+execve","score":1.5},{"name":"fork+/bin/sh","score":2},'
                      '{"name":"fork+exit","score":1.25}]')""")
            content = ("#### OS COMP TEST GROUP START lmbench-musl ####\n"
                       "sh: can't execute '/tmp/hello': Exec format error\n"
                       "#### OS COMP TEST GROUP END lmbench-musl ####\n"
                       "[contest-init] test runner wait status: 0\n"
                       "[CINPHAL] system shutdown, failure: false\n")
            parse_serial(la, content, judges, 0, False)
            pair = estimate(rv, la)
            self.assertTrue(pair['execution_warnings'])
            self.assertEqual(pair['estimate'], 1434.75)
            self.assertEqual(pair['estimate_without_hello'], 1431.25)
            self.assertEqual(len(pair['hello_dependent_items']), 2)
            parse_serial(la, content + 'system shutdown, failure: true\n', judges, 0, False)
            self.assertEqual(la['status'], 'INCOMPLETE')

    def test_shutdown_does_not_mask_failure(self):
        with TemporaryDirectory() as tmp:
            judges = Path(tmp)
            (judges / 'judge_iozone-musl.py').write_text("print('[]')")
            for end, status, expected in [('iozone-musl', 0, 'EXECUTED'),
                                          ('iozone-glibc', 0, 'INCOMPLETE'),
                                          ('iozone-musl', 31744, 'INCOMPLETE')]:
                content = ('#### OS COMP TEST GROUP START iozone-musl ####\n'
                           f'#### OS COMP TEST GROUP END {end} ####\n'
                           f'[contest-init] test runner wait status: {status}\n'
                           '[CINPHAL] system shutdown, failure: false\n')
                result = {'groups': {}}
                parse_serial(result, content, judges, 0, False)
                self.assertEqual(result['status'], expected)


if __name__ == '__main__':
    unittest.main()
