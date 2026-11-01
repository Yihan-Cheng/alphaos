#!/usr/bin/env python3
"""Record stage 3 comparison inputs without changing kernels or rerunning old tests."""
from pathlib import Path
import datetime
import hashlib
import json
import subprocess

root = Path(__file__).resolve().parents[1]
baseline = 'a12c0b10c0fabab93c1494ab522c68855e1f01c6'
upstream = '413b2c0f774c3e88f426ae7a1024cabcdc1a821c'
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-stage3-inputs')
out.mkdir(parents=True)

def git(*args):
    return subprocess.check_output(['git', *args], cwd=root)

def sha(path):
    h = hashlib.sha256()
    with path.open('rb') as stream:
        while chunk := stream.read(8 * 1024 * 1024):
            h.update(chunk)
    return h.hexdigest()

def save(name, data):
    (out / name).write_text(json.dumps(data, ensure_ascii=False, indent=2) + '\n')

(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；前置：固定工具链和 tests/runtime.lock.json 所列本地资源已准备。

```bash
cd {root}
python3 automation/stage3_snapshot.py
```

预期 PASS: stage3 input snapshot / 退出 0；源码或资源检查不通过则 FAIL / 退出 1。
本目录 source-files.json 固定实际内核/制盘输入，provenance.json 对比迁入文件哈希，
check*.log 为本次真实检查；result.json 引用历史测试，不把历史测试称为本次重跑。
本脚本仅记录来源和输入，不构建内核、不启动 QEMU、不评定性能。
''')
head = git('rev-parse', 'HEAD').decode().strip()
git('cat-file', '-e', baseline + '^{commit}')
folders = ['os', 'hal', 'utils', 'third_party', 'user', 'tests/guest']
single = ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml',
          'config/native-toolchains.lock.json', 'tests/runtime.lock.json']
names = git('ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', *folders, *single).decode().split('\0')
names = sorted({n for n in names if n and (root / n).is_file()})
manifest = {name: sha(root / name) for name in names}
save('source-files.json', manifest)
tracked = git('ls-tree', '-r', '--name-only', '-z', baseline, '--', *folders, *single).decode().rstrip('\0').split('\0')
changed = [n for n in sorted(set(tracked) | set(names))
           if n not in manifest or n not in tracked or
           hashlib.sha256(git('show', f'{baseline}:{n}')).hexdigest() != manifest[n]]
imported = json.loads((root / 'docs/baseline/imported-files.json').read_text())
assert imported['source_commit'] == upstream
provenance = {key: [] for key in ['unchanged_since_import', 'changed_since_import', 'excluded_or_removed']}
for item in imported['files']:
    path = root / item['path']
    # An ignored upstream executable is local-only, even when physically present.
    included = subprocess.run(['git', 'check-ignore', '-q', '--', item['path']], cwd=root).returncode != 0
    key = 'excluded_or_removed' if not path.is_file() or not included else (
        'unchanged_since_import' if sha(path) == item['sha256'] else 'changed_since_import')
    provenance[key].append(item['path'])
save('provenance.json', provenance)
checks = []
for name, cmd in [('check.log', ['make', 'check']), ('check-runtime.log', ['make', 'check-runtime'])]:
    with (out / name).open('w') as stream:
        stream.write('$ ' + ' '.join(cmd) + '\n'); stream.flush()
        proc = subprocess.run(cmd, cwd=root, stdout=stream, stderr=subprocess.STDOUT)
        stream.write(f'\nEXIT={proc.returncode}\n')
    checks.append({'command': cmd, 'exit_code': proc.returncode, 'log': name})
previous = json.loads((root / 'docs/baseline/closeout-results.json').read_text())
evidence = {}
for key in ['native_source_build', 'clean_source_build', 'runtime', 'official', 'licenses', 'boot_acceptance']:
    path = root / previous[key]['evidence']
    evidence[key] = {'path': previous[key]['evidence'], 'available': path.is_file(),
                     'sha256': sha(path) if path.is_file() else None,
                     'historical_status': previous[key]['status'], 'rerun': False}
locks = {n: sha(root / n) for n in ['tests/runtime.lock.json', 'config/native-toolchains.lock.json',
          'docs/baseline/chronix-source-lock.json', 'docs/baseline/lwext4-source-lock.json']}
artifacts = []
acceptance = root / previous['boot_acceptance']['evidence']
if acceptance.is_file():
    for arch, build in json.loads(acceptance.read_text())['builds'].items():
        for role, name, expected in [
            ('kernel', build['artifact'], build['artifact_sha256']),
            ('native_library', build['native_library'], build['native_library_sha256']),
            ('native_compiler', build['native_toolchain']['compiler'], build['native_toolchain']['compiler_sha256']),
        ]:
            path = root / name
            actual = sha(path) if path.is_file() else None
            artifacts.append({'architecture': arch, 'role': role, 'path': name,
                              'sha256': actual, 'matches_last_acceptance': actual == expected})
status = 'PASS' if (not changed and all(c['exit_code'] == 0 for c in checks)
                    and all(e['available'] for e in evidence.values()) and len(artifacts) == 6
                    and all(a['matches_last_acceptance'] for a in artifacts)) else 'FAIL'
result = {'status': status, 'scope': 'LOCAL_INPUT_AUDIT_ONLY', 'head': head,
          'alphaos_comparison_commit': baseline, 'upstream_comparison_commit': upstream,
          'kernel_and_guest_input_differences_from_comparison': changed,
          'source_manifest_sha256': sha(out / 'source-files.json'), 'locks': locks,
          'provenance_counts': {key: len(items) for key, items in provenance.items()},
          'historical_evidence': evidence, 'checks': checks,
          'artifacts': artifacts,
          'worktree_status': git('status', '--short').decode(),
          'runtime_retested': False, 'performance_measured': False, 'runner_sha256': sha(Path(__file__))}
save('result.json', result)
print(f'{status}: stage3 input snapshot; {out.relative_to(root)}')
raise SystemExit(0 if status == 'PASS' else 1)
