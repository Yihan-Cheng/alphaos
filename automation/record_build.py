#!/usr/bin/env python3
"""Record actual kernel artifacts, source inputs, and vendored native libraries."""
from pathlib import Path
import datetime
import hashlib
import json
import os
import struct
import subprocess
import sys
root = Path(__file__).resolve().parents[1]
arch = sys.argv[1]
target, name, machine = {'riscv64': ('riscv64gc-unknown-none-elf', 'kernel-rv', 243),
                         'loongarch64': ('loongarch64-unknown-none', 'kernel-la', 258)}[arch]
elf = root / f'target/baseline/{target}/release/alphaos-kernel'
header = elf.read_bytes()[:64]
assert header[:6] == b'\x7fELF\x02\x01' and struct.unpack_from('<H', header, 18)[0] == machine
expected_entry = {'riscv64': 0x80200000, 'loongarch64': 0x9000000090000000}[arch]
assert (root / name).read_bytes()[:64] == header, 'published kernel is not the linked ELF'
assert struct.unpack_from('<Q', header, 24)[0] == expected_entry, 'ELF entry differs from the QEMU boot contract'
paths = [root / n for n in ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml', 'config/native-toolchains.lock.json']]
for folder in ['os', 'hal', 'utils', 'third_party', 'automation', 'user']:
    paths.extend(p for p in (root / folder).rglob('*') if p.is_file() and '__pycache__' not in p.parts and p.suffix != '.pyc')
digest = hashlib.sha256()
for p in sorted(paths):
    digest.update(str(p.relative_to(root)).encode() + b'\0' + p.read_bytes())
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
native = root / f'target/native/{arch}/src/liblwext4.a'
def git_value(args):
    if not (root / '.git').exists():
        return None
    result = subprocess.run(['git', *args], cwd=root, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None

git_status = git_value(['status', '--porcelain'])
result = {'status': 'PASS', 'suite': 'kernel-release-build-v1', 'architecture': arch,
          'target': target, 'features': ['net', 'smp'] if os.environ.get('ALPHAOS_SMP') == '1' else ['net'], 'autotest': False,
          'rustc': subprocess.check_output(['rustc', '--version'], text=True).strip(),
          'cargo': subprocess.check_output(['cargo', '--version'], text=True).strip(),
          'base_head': git_value(['rev-parse', 'HEAD']),
          'worktree_dirty': bool(git_status) if git_status is not None else None,
          'source_sha256': digest.hexdigest(), 'rustflags': os.environ.get('RUSTFLAGS'),
          'ip': os.environ.get('IP'), 'gateway': os.environ.get('GATEWAY'),
          'elf': str(elf.relative_to(root)), 'elf_sha256': sha(elf),
          'elf_entry_virtual': hex(struct.unpack_from('<Q', header, 24)[0]),
          'artifact': name, 'artifact_sha256': sha(root / name),
          'artifact_bytes': (root / name).stat().st_size,
          'native_library': str(native.relative_to(root)), 'native_library_sha256': sha(native),
          'native_library_mode': 'built-from-pinned-C-source', 'native_toolchain': json.loads((root / '.cache/native/toolchains.json').read_text())[arch], 'runtime_tested': False}
stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-build-{arch}'
out.mkdir(parents=True)
(out / 'README.md').write_text(
    f'# 执行区域\n\n终端：Linux / WSL Bash。\n\n```bash\ncd {root}\nmake kernel-{"rv" if arch == "riscv64" else "la"}\n```\n\n'
    f'预期：退出 0，输出 PASS: {arch} {name}。依赖和固定工具链见 docs/02-build-and-test.md。\n'
    f'本机原生库从第三方固定 C 源码构建；交叉编译器归档与哈希见 config/native-toolchains.lock.json。\n'
    f'产物：{root / name}；本目录 result.json 为本次构建记录。未执行用户态测试。\n')
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print('PASS:', arch, name, result['artifact_bytes'], 'bytes;', out.relative_to(root))
