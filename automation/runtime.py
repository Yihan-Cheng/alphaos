#!/usr/bin/env python3
"""Prepare and verify the historical test profile; print or execute its exact QEMU command."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
lock = json.loads((root / 'tests/runtime.lock.json').read_text())

def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        while chunk := stream.read(8 * 1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()

def verify(path, expected):
    if not path.is_file() or sha(path) != expected:
        raise SystemExit(f'Missing or SHA-256 mismatched resource: {path}')

def import_file(src, dest, expected):
    verify(src, expected)
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists():
        verify(dest, expected)
        return
    with tempfile.TemporaryDirectory(dir=dest.parent) as temp:
        staging = Path(temp) / 'resource'
        subprocess.run(['cp', '--sparse=always', '--', str(src), str(staging)], check=True)
        verify(staging, expected)
        staging.chmod(0o444)
        staging.replace(dest)

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('action', choices=['prepare', 'check', 'plan', 'run'])
parser.add_argument('--image', type=Path, help='local historical image with the locked hash')
parser.add_argument('--firmware', type=Path, help='OpenSBI file with the locked hash')
parser.add_argument('--arch', choices=['riscv64', 'loongarch64'], default='riscv64')
args = parser.parse_args()
image = lock['image']; fw = lock['architectures']['riscv64']['firmware']
if args.action == 'prepare':
    source = args.image or root / image['repository_path']
    if args.image and lock.get('parent_image') and sha(source) == lock['parent_image']['sha256']:
        subprocess.run([os.sys.executable, str(root / 'automation/prepare_runtime_image.py'), '--image', str(source)], check=True)
        source = root / image['repository_path']
    import_file(source, root / image['repository_path'], image['sha256'])
    import_file(args.firmware or Path(fw['distribution_path']), root / fw['repository_path'], fw['sha256'])
verify(root / image['repository_path'], image['sha256'])
verify(root / fw['repository_path'], fw['sha256'])
executables = {}
for arch, profile in lock['architectures'].items():
    executable = shutil.which(os.environ.get('KERNEL_QEMU_RV' if arch == 'riscv64' else 'KERNEL_QEMU_LA', profile['qemu_command']))
    if not executable:
        raise SystemExit(f'Missing QEMU: {profile["qemu_command"]}')
    verify(Path(executable), profile['qemu_sha256'])
    version = subprocess.check_output([executable, '--version'], text=True).splitlines()[0]
    if version != profile['qemu_version']:
        raise SystemExit(f'QEMU version mismatch: {version}')
    executables[arch] = executable
if args.action in ['prepare', 'check']:
    print('PASS: runtime image, firmware and both QEMU binaries match lock; user-mode NOT_RUN')
    raise SystemExit(0)
profile = lock['architectures'][args.arch]
main_disk = Path(os.environ.get('ALPHAOS_TEST_DISK', str(root / image['repository_path']))).resolve()
data_disk = Path(os.environ.get('ALPHAOS_DATA_DISK', str(root / image['repository_path']))).resolve()
for disk in [main_disk, data_disk]:
    verify(disk, image['sha256'])
values = {'root': str(root), 'main_disk': str(main_disk), 'data_disk': str(data_disk)}
command = [executables[args.arch], *[arg.format(**values) for arg in profile['arguments']]]
if args.action == 'plan':
    print(shlex.join(command))
    print('NOT_RUN: command prepared; no kernel or user-mode acceptance performed')
else:
    if not (root / profile['kernel']).is_file():
        raise SystemExit('Kernel missing: build the selected architecture first')
    os.execv(command[0], command)
