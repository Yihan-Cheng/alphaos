#!/usr/bin/env python3
"""Build once, then require three fresh, consecutive user-shell runs per architecture."""
from pathlib import Path
import datetime
import hashlib
import json
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-boot-accept'
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；前置：固定 Rust/QEMU、vendor、锁定镜像与固件已准备。

```bash
cd {root}
make accept-boot
```

预期退出 0，输出 PASS: dual-architecture boot acceptance (3/3 each)。脚本先 make test，再为每架构创建 3 次新的 QEMU/snapshot。
本目录 result.json 列出六次真实记录路径；build.log / 各次 .log 为命令输出，单次目录含 serial.log、commands.json、result.json。
任一次失败即停止且整体 FAIL；不从既有结果凑数。阶段验收不等于正式测例、压力或 SMP 测试。
''')

def sha(p):
    return hashlib.sha256(p.read_bytes()).hexdigest()

def inputs():
    files = [root / n for n in ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml', 'Makefile', 'config/native-toolchains.lock.json', 'tests/runtime.lock.json', 'tests/unit/memory_contract.rs']]
    for folder in ['src', 'os', 'hal', 'utils', 'user', 'third_party', 'automation']:
        files.extend(p for p in (root / folder).rglob('*') if p.is_file() and '__pycache__' not in p.parts and p.suffix != '.pyc')
    return {str(p.relative_to(root)): sha(p) for p in sorted(files)}

initial = inputs()
(out / 'source-files.json').write_text(json.dumps(initial, indent=2) + '\n')
result = {'status': 'FAIL', 'suite': 'dual-architecture-boot-accept-v1', 'required_runs_per_architecture': 3,
          'started_utc': stamp, 'source_manifest_sha256': sha(out / 'source-files.json'),
          'runtime_lock_sha256': sha(root / 'tests/runtime.lock.json'), 'runs': [], 'failure': None}
try:
    with (out / 'build.log').open('w') as stream:
        stream.write('$ make test\n'); stream.flush()
        p = subprocess.run(['make', 'test'], cwd=root, stdout=stream, stderr=subprocess.STDOUT)
        stream.write(f'\nEXIT={p.returncode}\n')
    if p.returncode:
        raise RuntimeError('make test failed')
    builds = {}
    for arch in ['riscv64', 'loongarch64']:
        p = sorted((root / 'tests/results').glob(f'*-build-{arch}/result.json'))[-1]
        builds[arch] = json.loads(p.read_text())
        builds[arch]['evidence'] = str(p.relative_to(root))
    if builds['riscv64']['source_sha256'] != builds['loongarch64']['source_sha256']:
        raise RuntimeError('Architecture builds have different source inputs')
    result['builds'] = builds
    for arch in ['riscv64', 'loongarch64']:
        for count in range(1, 4):
            before = set((root / 'tests/results').glob(f'*-smoke-{arch}/result.json'))
            with (out / f'{arch}-{count}.log').open('w') as stream:
                stream.write(f'$ python3 automation/smoke.py --arch {arch}\n'); stream.flush()
                p = subprocess.run([sys.executable, str(root / 'automation/smoke.py'), '--arch', arch], cwd=root, stdout=stream, stderr=subprocess.STDOUT)
                stream.write(f'\nEXIT={p.returncode}\n')
            after = set((root / 'tests/results').glob(f'*-smoke-{arch}/result.json')) - before
            if len(after) != 1:
                raise RuntimeError('Single-run evidence missing or ambiguous')
            path = after.pop(); data = json.loads(path.read_text())
            row = {'architecture': arch, 'run': count, 'exit_code': p.returncode,
                   'evidence': str(path.relative_to(root)), 'status': data['status'],
                   'result_sha256': sha(path), 'serial_sha256': sha(path.parent / 'serial.log'),
                   'commands_sha256': sha(path.parent / 'commands.json')}
            result['runs'].append(row)
            if p.returncode or data['status'] != 'PASS' or len(data['checks']) != 9 or not all(c['passed'] for c in data['checks']):
                raise RuntimeError(f'{arch} run {count} failed')
            if not data.get('base_image_unchanged') or data.get('termination') != 'requested-qmp-quit-after-checks':
                raise RuntimeError('Snapshot or controlled termination validation failed')
            if data['kernel_sha256'] != builds[arch]['artifact_sha256'] or data['source_sha256'] != builds[arch]['source_sha256']:
                raise RuntimeError('Kernel or source changed between runs')
            if data['runtime_lock_sha256'] != result['runtime_lock_sha256']:
                raise RuntimeError('Runtime profile changed between runs')
            print(f'PASS: {arch} {count}/3', flush=True)
    if inputs() != initial:
        raise RuntimeError('Build or runner inputs changed during acceptance')
    result['source_inputs_unchanged'] = True
    result['status'] = 'PASS'
except Exception as exc:
    result['failure'] = f'{type(exc).__name__}: {exc}'
finally:
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(f"{result['status']}: dual-architecture boot acceptance (3/3 each); {out.relative_to(root)}")
if result['failure']:
    print(result['failure'])
raise SystemExit(0 if result['status'] == 'PASS' else 1)
