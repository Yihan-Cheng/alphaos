#!/usr/bin/env python3
"""Audit the reviewed capability matrix against source and actual per-architecture evidence.

This checks traceability, not correctness of untested semantics or complete Linux ABI coverage.
"""
from pathlib import Path
from collections import Counter
import csv
import argparse
import datetime
import hashlib
import json
import subprocess

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--matrix', type=Path, default=root / 'docs/baseline/stage3-capabilities.csv')
args = parser.parse_args()
matrix = args.matrix.resolve()
if not matrix.is_relative_to(root):
    parser.error('Matrix must be inside this repository')
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-capabilities')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；本机源树和矩阵引用的真实测试日志已准备，日志不随 Git 分发。

```bash
cd {root}
python3 automation/check_capabilities.py --matrix {matrix.relative_to(root)}
```

预期 PASS: capability matrix traceability / 退出 0；缺失或不匹配则 FAIL / 退出 1。
本目录 result.json 记录矩阵、源码和证据哈希、统计及错误；不启动 QEMU、不证明未测语义。
新机器应先取得历史证据或运行对应场景后人工审阅更新矩阵引用，不复制 PASS 替代真实测试。
''')
errors = []
rows = list(csv.DictReader(matrix.open(newline='')))
sources = {}; evidence = {}; identifiers = set()

def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()

def local(name):
    path = (root / name).resolve()
    if not path.is_relative_to(root):
        raise ValueError('External source/evidence path')
    return path

for row in rows:
    try:
        if row['id'] in identifiers:
            raise ValueError('Duplicate row ID')
        identifiers.add(row['id'])
        if row['implementation_state'] not in {'COMPLETE', 'PARTIAL', 'STUB', 'UNVERIFIED', 'UNSUPPORTED'}:
            raise ValueError('Unknown implementation state')
        path = local(row['source_path']); lines = path.read_text().splitlines()
        if sha(path) != row['source_sha256'] or row['source_symbol'] not in lines[int(row['source_line']) - 1]:
            raise ValueError('Source changed or incorrect source location')
        sources[row['source_path']] = sha(path)
        if not row['unverified_boundary']:
            raise ValueError('Missing scope boundary')
        for arch, prefix in [('riscv64', 'rv'), ('loongarch64', 'la')]:
            status = row[prefix + '_runtime_status']
            if status not in {'PASS', 'FAIL', 'NOT_RUN', 'SKIP'}:
                raise ValueError('Unknown runtime status')
            paths = list(filter(None, row[prefix + '_evidence'].split('|')))
            checks = list(filter(None, row[prefix + '_checks'].split('|')))
            if status in {'NOT_RUN', 'SKIP'}:
                if paths or checks or not row[prefix + '_failure_type']:
                    raise ValueError('Unexecuted case has evidence or no explanation')
                continue
            if not paths or len(paths) != len(checks) or not row['tested_contract']:
                raise ValueError('Missing tested contract or ambiguous evidence/check mapping')
            statuses = []
            for name, check in zip(paths, checks):
                path = local(name); data = json.loads(path.read_text())
                if data['architecture'] != arch:
                    raise ValueError('Evidence from another architecture')
                evidence[name] = {'sha256': sha(path), 'architecture': arch,
                                  'status': data['status'], 'build_record': data.get('build_record'),
                                  'source_sha256': data.get('source_sha256'), 'kernel_sha256': data.get('kernel_sha256'),
                                  'cpus': data.get('cpus'), 'runtime_lock_sha256': data.get('runtime_lock_sha256')}
                if check == '__suite__':
                    statuses.append(data['status'])
                else:
                    matching = [c for c in data['checks'] if c['name'] == check]
                    if len(matching) != 1:
                        raise ValueError('Missing/ambiguous actual guest check')
                    statuses.append('PASS' if data['status'] == 'PASS' and matching[0]['passed'] else 'FAIL')
                if statuses[-1] == 'PASS' and data['qemu_exit_code'] != 0:
                    raise ValueError('PASS evidence has abnormal QEMU exit')
            derived = 'PASS' if all(s == 'PASS' for s in statuses) else 'FAIL'
            if status != derived:
                raise ValueError('Matrix status disagrees with real test evidence')
    except (OSError, ValueError, KeyError, IndexError) as exc:
        errors.append(f"{row.get('id', '?')}: {exc}")
groups = {r['group'] for r in rows}
if not {'process', 'mm', 'fs', 'signal', 'ipc', 'network'}.issubset(groups):
    errors.append('Missing required functional group')
baseline = 'a12c0b10c0fabab93c1494ab522c68855e1f01c6'
core = ['os', 'hal', 'utils', 'third_party', 'user', 'tests/guest', 'Cargo.toml', 'Cargo.lock',
        'rust-toolchain.toml', '.cargo/config.toml', 'config/native-toolchains.lock.json', 'tests/runtime.lock.json']
# This review uses the unchanged stage 1/2 implementation as its comparison.
diff = subprocess.check_output(['git', 'diff', '--name-only', baseline, '--', *core], cwd=root, text=True).splitlines()
untracked = subprocess.check_output(['git', 'ls-files', '--others', '--exclude-standard', '--', *core], cwd=root, text=True).splitlines()
if diff or untracked:
    errors.append('Core inputs differ from reviewed baseline; review and update matrix scope')
result = {'status': 'PASS' if not errors else 'FAIL', 'task': 'S3-02',
          'scope': 'MANUALLY_REVIEWED_SCENARIOS_NOT_FULL_SYSCALL_ABI_CERTIFICATION',
          'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip(),
          'matrix': str(matrix.relative_to(root)), 'matrix_sha256': sha(matrix),
          'rows': len(rows), 'implementation_states': {state: sum(r['implementation_state'] == state for r in rows)
                  for state in ['COMPLETE', 'PARTIAL', 'STUB', 'UNVERIFIED', 'UNSUPPORTED']},
          'runtime_states': {arch: dict(Counter(r[p + '_runtime_status'] for r in rows))
                             for arch, p in [('riscv64', 'rv'), ('loongarch64', 'la')]},
          'sources': sources, 'evidence': evidence, 'errors': errors,
          'core_input_diff': diff, 'core_input_untracked': untracked,
          'runtime_retested_by_this_command': False, 'performance_measured': False,
          'runner_sha256': sha(Path(__file__))}
(out / 'result.json').write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
print(f"{result['status']}: capability matrix traceability; {out.relative_to(root)}")
for error in errors:
    print(error)
raise SystemExit(0 if not errors else 1)
