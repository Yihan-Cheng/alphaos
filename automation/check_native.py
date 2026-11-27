#!/usr/bin/env python3
"""Delete only generated native outputs, rebuild, and verify both C archives and source override."""
from pathlib import Path
import datetime
import hashlib
import json
import shutil
import struct
import subprocess

root = Path(__file__).resolve().parents[1]
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-native')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；固定 Rust、Make、CMake、curl 和锁定 musl 工具链可用。

```bash
cd {root}
make check-native
```

预期 PASS: lwext4 native source rebuild、退出 0。删除的只有 target/native 下可重建输出；第三方源树不含 .a。
本目录 build-*.log 和 result.json 保存真实编译、编译器哈希、归档成员及 ELF 机器号；随后用 make accept-boot 验证运行。
''')
rows = []; failure = None
try:
    assert not list((root / 'third_party/lwext4_rust').rglob('*.a')), 'Source tree contains a precompiled archive'
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--offline', '--format-version', '1'], cwd=root, stderr=subprocess.DEVNULL, text=True))
    pkg = next(p for p in metadata['packages'] if p['name'] == 'lwext4_rust')
    assert Path(pkg['manifest_path']).resolve() == root / 'third_party/lwext4_rust/Cargo.toml'
    for arch, machine in [('riscv64', 243), ('loongarch64', 258)]:
        build = root / 'target/native' / arch
        if build.exists():
            shutil.rmtree(build)
        with (out / f'build-{arch}.log').open('w') as stream:
            cmd = ['./automation/build.sh', arch]; stream.write('$ ' + ' '.join(cmd) + '\n'); stream.flush()
            p = subprocess.run(cmd, cwd=root, stdout=stream, stderr=subprocess.STDOUT)
            stream.write(f'\nEXIT={p.returncode}\n')
        if p.returncode:
            raise RuntimeError(f'Native rebuild failed: {arch}')
        lib = build / 'src/liblwext4.a'
        receipt = json.loads((root / '.cache/native/toolchains.json').read_text())[arch]
        compiler = root / receipt['compiler']
        ar = compiler.with_name(compiler.name.removesuffix('-gcc') + '-ar')
        members = subprocess.check_output([str(ar), 't', str(lib)], text=True).splitlines()
        assert members and 'ulibc.c.o' in members
        obj = subprocess.check_output([str(ar), 'p', str(lib), members[0]])
        assert obj[:4] == b'\x7fELF' and struct.unpack_from('<H', obj, 18)[0] == machine
        rows.append({'architecture': arch, 'status': 'PASS', 'exit_code': p.returncode, 'native_library_mode': 'built-from-pinned-C-source', 'library_sha256': hashlib.sha256(lib.read_bytes()).hexdigest(), 'object_count': len(members), 'object_machine': machine, 'toolchain': receipt})
except Exception as exc:
    failure = f'{type(exc).__name__}: {exc}'
status = 'PASS' if failure is None and len(rows) == 2 else 'FAIL'
(out / 'result.json').write_text(json.dumps({'status': status, 'source_tree_contains_archives': False, 'architectures': rows, 'failure': failure}, indent=2) + '\n')
print(f'{status}: lwext4 native source rebuild; {out.relative_to(root)}')
if failure:
    print(failure)
raise SystemExit(0 if status == 'PASS' else 1)
