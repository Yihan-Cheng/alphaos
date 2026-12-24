#!/usr/bin/env python3
"""Estimate the Dec 23 score from two complete eval_official.py result files.

The release judges also produce a glibc libctest result. The Dec 23 report
has no score column for it. Pool LTP raw points per libc *before* the cap.
"""
import argparse
import json
import math
from pathlib import Path


def estimate(rv, la):
    for key in ('judge_revision', 'container_digest', 'icount_shift', 'qemu_version'):
        if key not in rv or key not in la or rv[key] != la[key]:
            raise ValueError(f'inconsistent or missing {key}')
    if rv.get('base_head') != la.get('base_head'):
        raise ValueError('different base commits')
    if rv.get('source_sha256') != la.get('source_sha256'):
        raise ValueError('different kernel source snapshots')
    if bool(rv.get('auxiliary_disk_sha256')) != bool(la.get('auxiliary_disk_sha256')):
        raise ValueError('different disk topologies')
    names = ('basic', 'busybox', 'lua', 'libctest', 'cyclictest', 'netperf',
             'iperf', 'libcbench', 'iozone', 'lmbench', 'ltp')
    groups = {f'{name}-{libc}' for name in names for libc in ('musl', 'glibc')}
    for result, arch in ((rv, 'riscv64'), (la, 'loongarch64')):
        if result['architecture'] != arch or result['status'] != 'EXECUTED':
            raise ValueError(f'{arch} missing or incomplete')
        if (not result.get('runner_ok') or result.get('kernel_panic')
                or result.get('timed_out') or result.get('runner_errors')
                or not result.get('clean_shutdown') or result.get('qemu_exit_code') != 0):
            raise ValueError(f'{arch} abnormal termination')
        if set(result['groups']) != groups:
            raise ValueError(f'{arch} unexpected group set')
        for name, group in result['groups'].items():
            score = group['raw_score']
            if not (group['started'] and group['ended'] and score is not None
                    and math.isfinite(score) and score >= 0):
                raise ValueError(f'{arch} incomplete or invalid {name}')
    rows = {}
    for key in sorted(groups - {'libctest-glibc'}):
        values = [r['groups'][key]['raw_score'] for r in (rv, la)]
        combined = sum(values)
        if key.startswith('ltp-'):
            combined = 500 * math.log10(1 + 9 * min(combined, 10000) / 10000)
        rows[key] = dict(rv_raw=values[0], la_raw=values[1], points=combined)
    total = sum(g['points'] for g in rows.values())
    warnings = {}
    suspect = []
    for result in (rv, la):
        arch = result['architecture']
        for group, lines in result.get('execution_warnings', {}).items():
            warnings[f'{arch}/{group}'] = lines
            if not group.startswith('lmbench-') or not any('/tmp/hello' in line for line in lines):
                continue
            # The helper is used by both subtests. An error in the shell
            # variant alone does not prove execve also failed. Exclude both
            # in the sensitivity calculation, not in the judge total.
            for item in result['groups'][group]['items']:
                if any(tag in item['name'] for tag in ('fork+execve', 'fork+/bin/sh')):
                    suspect.append(dict(architecture=arch, group=group, name=item['name'],
                                        points=item['score']))
    return dict(scope='LOCAL_ESTIMATE_DEC23', icount_shift=rv['icount_shift'],
                platform_score=None, kernels=[r['kernel_sha256'] for r in (rv, la)],
                base_head=rv.get('base_head'), source_sha256=rv.get('source_sha256'),
                execution_warnings=warnings, hello_dependent_items=suspect,
                estimate_without_hello=total - sum(x['points'] for x in suspect),
                groups=rows, estimate=total)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('rv', type=Path)
    parser.add_argument('la', type=Path)
    args = parser.parse_args()
    try:
        pair = estimate(json.loads(args.rv.read_text()), json.loads(args.la.read_text()))
    except (OSError, ValueError, KeyError, TypeError) as exc:
        parser.error(str(exc))
    print(json.dumps(pair, indent=2))


if __name__ == '__main__':
    main()
