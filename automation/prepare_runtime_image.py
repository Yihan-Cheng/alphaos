#!/usr/bin/env python3
"""Derive a dual-architecture smoke disk from the locked historical parent, never modifying it."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import shutil
import struct
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--image', type=Path, required=True, help='original historical parent disk')
parser.add_argument('--output', type=Path, default=root / '.cache/runtime/alphaos-smoke.img')
args = parser.parse_args()
lock = json.loads((root / 'tests/runtime.lock.json').read_text())
parent = lock.get('parent_image', lock['image'])

def sha(p):
    h = hashlib.sha256()
    with p.open('rb') as f:
        while block := f.read(8 * 1024 * 1024):
            h.update(block)
    return h.hexdigest()

source = args.image.resolve(); output = args.output.resolve()
if source == output or sha(source) != parent['sha256']:
    raise SystemExit('Parent image hash mismatch or output would overwrite parent')
debugfs = shutil.which('debugfs')
if not debugfs:
    raise SystemExit('Install e2fsprogs (debugfs) before preparing the derived test image')
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-image')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；前置：固定 Rust 工具链、vendor、e2fsprogs/debugfs 和锁定原始历史镜像。

```bash
cd {root}
python3 automation/prepare_runtime_image.py --image {source} --output {output}
```

预期退出 0，输出 PASS: derived runtime image；父镜像不变。本目录 result.json / build-*.log / debugfs.log 为真实结果。
脚本构建两架构 initproc，只修改父盘的临时副本；固定 debugfs 时间并逐一读回 ELF 校验。
''')
metadata = {'parent_sha256': parent['sha256'], 'recipe': 'alphaos-initproc-and-probes-v2',
            'fixed_time': '20260101000000', 'debugfs_sha256': sha(Path(debugfs)),
            'debugfs_version': subprocess.run([debugfs, '-V'], capture_output=True, text=True).stderr.strip(),
            'initproc': {}}
env = os.environ.copy(); env['RUSTUP_TOOLCHAIN'] = 'nightly-2025-01-18'; env['CARGO_TARGET_DIR'] = str(root / 'target/users')
for arch, target, machine in [('riscv64', 'riscv64gc-unknown-none-elf', 243), ('loongarch64', 'loongarch64-unknown-none', 258)]:
    env['RUSTFLAGS'] = f'-Cdebuginfo=0 -Cstrip=debuginfo --remap-path-prefix={root}=/alphaos' + (' -Ctarget-feature=-lsx,-lasx' if arch == 'loongarch64' else '')
    cmd = ['cargo', 'build', '--locked', '--offline', '--release', '--target', target, '-p', 'user_lib', '--bin', 'initproc']
    with (out / f'build-{arch}.log').open('w') as log:
        log.write('$ ' + ' '.join(cmd) + '\n'); log.flush()
        p = subprocess.run(cmd, cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT)
        log.write(f'\nEXIT={p.returncode}\n')
    if p.returncode:
        raise SystemExit(f'initproc build failed: {arch}; {out}')
    binary = root / f'target/users/{target}/release/initproc'
    header = binary.read_bytes()[:64]
    if header[:6] != b'\x7fELF\x02\x01' or struct.unpack_from('<H', header, 18)[0] != machine:
        raise SystemExit('initproc has wrong architecture')
    metadata['initproc'][arch] = {'target': target, 'binary': str(binary.relative_to(root)), 'sha256': sha(binary)}
subprocess.run(['python3', str(root / 'automation/prepare_native_tools.py')], check=True)
metadata['probes'] = {}
tools = json.loads((root / '.cache/native/toolchains.json').read_text())
for arch in ['riscv64', 'loongarch64']:
    compiler = root / tools[arch]['compiler']
    binary = root / f'target/users/{arch}/abi-probe'
    binary.parent.mkdir(parents=True, exist_ok=True)
    flags = ['-march=rv64gc', '-mabi=lp64d'] if arch == 'riscv64' else ['-mabi=lp64d', '-mno-lsx', '-mno-lasx']
    cmd = [str(compiler), '-static', '-O2', '-g0', '-fno-pie', '-no-pie', *flags, str(root / 'tests/guest/abi_probe.c'), '-o', str(binary)]
    subprocess.run(cmd, check=True)
    metadata['probes'][arch] = {'binary': str(binary.relative_to(root)), 'sha256': sha(binary)}
expected = lock.get('derived_image', {})
if expected and metadata['initproc'] != expected['initproc']:
    raise SystemExit('initproc inputs differ from locked recipe; inspect and update lock explicitly')
if expected and metadata['debugfs_sha256'] != expected['debugfs_sha256']:
    raise SystemExit('debugfs differs from locked recipe')
output.parent.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(prefix='alphaos-disk-') as temp:
    temp = Path(temp); disk = temp / 'derived.img'
    subprocess.run(['cp', '--sparse=always', '--', str(source), str(disk)], check=True); disk.chmod(0o600)
    lines = ['set_current_time 20260101000000', 'rm /riscv/initproc']
    for arch, folder in [('riscv64', 'riscv'), ('loongarch64', 'loongarch')]:
        binary = temp / f'initproc-{arch}'
        shutil.copy2(root / metadata['initproc'][arch]['binary'], binary)
        lines += [f'write {binary} /{folder}/initproc', f'set_inode_field /{folder}/initproc mode 0100755']
        probe = temp / f'abi-probe-{arch}'
        shutil.copy2(root / metadata['probes'][arch]['binary'], probe)
        lines += [f'write {probe} /{folder}/alphaos-probe', f'set_inode_field /{folder}/alphaos-probe mode 0100755']
    script = temp / 'debugfs.commands'; script.write_text('\n'.join(lines) + '\n')
    with (out / 'debugfs.log').open('w') as stream:
        p = subprocess.run([debugfs, '-w', '-f', str(script), str(disk)], env={**os.environ, 'TZ': 'UTC'}, stdout=stream, stderr=subprocess.STDOUT)
    if p.returncode:
        raise SystemExit('debugfs failed')
    for arch, folder in [('riscv64', 'riscv'), ('loongarch64', 'loongarch')]:
        dumped = temp / f'check-{arch}'
        subprocess.run([debugfs, '-R', f'dump /{folder}/initproc {dumped}', str(disk)], check=True, capture_output=True)
        if not dumped.is_file() or sha(dumped) != metadata['initproc'][arch]['sha256']:
            raise SystemExit('Image readback differs from compiled initproc')
    for arch, folder in [('riscv64', 'riscv'), ('loongarch64', 'loongarch')]:
        dumped = temp / f'probe-check-{arch}'
        subprocess.run([debugfs, '-R', f'dump /{folder}/alphaos-probe {dumped}', str(disk)], check=True, capture_output=True)
        if not dumped.is_file() or sha(dumped) != metadata['probes'][arch]['sha256']:
            raise SystemExit('Image probe readback differs from compiled binary')
    metadata['sha256'] = sha(disk); metadata['size'] = disk.stat().st_size
    if expected and metadata['sha256'] != lock['image']['sha256']:
        raise SystemExit('Derived image differs from locked hash; original output preserved')
    if output.exists():
        if sha(output) != metadata['sha256']:
            raise SystemExit('Output exists with a different hash; move it aside explicitly')
    else:
        subprocess.run(['cp', '--sparse=always', '--', str(disk), str(output)], check=True); output.chmod(0o444)
if sha(source) != parent['sha256']:
    raise SystemExit('Parent image changed unexpectedly')
metadata['status'] = 'PASS'; metadata['parent_unchanged'] = True
(out / 'result.json').write_text(json.dumps(metadata, indent=2) + '\n')
print('PASS: derived runtime image', metadata['sha256'], ';', out.relative_to(root))
