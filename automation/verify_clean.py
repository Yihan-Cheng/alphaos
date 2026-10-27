#!/usr/bin/env python3
"""Export only project sources, then rebuild with empty Cargo home and target."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import shutil
import subprocess
import tempfile

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--archive', type=Path, help='verified vendor archive for offline reproduction')
args = parser.parse_args()
if args.archive:
    args.archive = args.archive.resolve()
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-clean')
out.mkdir(parents=True)
commands = [['make', 'prepare-baseline'], ['make', 'test']]
(out / 'README.md').write_text(f'''# 执行区域

终端：Linux / WSL Bash。前置条件：固定 Rust 工具链、Python 3.12+、Make、cargo-binutils；首次下载 vendor 需要网络。

```bash
cd {root}
python3 automation/verify_clean.py{(' --archive ' + str(args.archive)) if args.archive else ''}
```

预期退出 0，输出 PASS: clean dual-architecture build；本目录 result.json 与 prepare.log/test.log 保存实际结果。
脚本从当前工作树导出非忽略源码，不导出 .git、vendor、target、缓存、旧产物或历史日志；在临时目录中使用空 CARGO_HOME、空 target 构建。
允许使用已安装的固定 Rustup 工具链和 PATH 中工具，隔离依赖缓存不等于全新操作系统。临时目录检查后自动清理。
''')
files = subprocess.check_output(['git', 'ls-files', '--cached', '--others', '--exclude-standard', '-z'], cwd=root).decode().split('\0')
files = [name for name in files if name and (root / name).is_file()]
manifest = {name: hashlib.sha256((root / name).read_bytes()).hexdigest() for name in sorted(files)}
(out / 'source-files.json').write_text(json.dumps(manifest, indent=2) + '\n')
result = {'status': 'FAIL', 'commands': [], 'source_file_count': len(files),
          'base_head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip(),
          'source_manifest_sha256': hashlib.sha256((out / 'source-files.json').read_bytes()).hexdigest(),
          'git_exported': False, 'cargo_home_initially_empty': True, 'target_initially_absent': True,
          'vendor_downloaded_in_clean_directory': not bool(args.archive), 'dependency_mode': 'offline-archive' if args.archive else 'network', 'native_library_mode': 'built-from-pinned-C-source',
          'runtime_tested': False}
with tempfile.TemporaryDirectory(prefix='alphaos-clean-') as temp:
    clean = Path(temp) / 'alphaos'
    clean.mkdir()
    for name in files:
        dest = clean / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(root / name, dest)
    if args.archive:
        archive = clean / '.cache/chronix-vendor.tar.xz'
        archive.parent.mkdir()
        shutil.copy2(args.archive, archive)
        result['archive_sha256'] = hashlib.sha256(archive.read_bytes()).hexdigest()
        native_lock = json.loads((root / 'config/native-toolchains.lock.json').read_text())
        for item in native_lock['toolchains'].values():
            name = item['triple'] + '.tar.xz'
            src = root / '.cache/native/downloads' / name
            assert src.is_file(), 'Prepare pinned native archives first: make prepare-native'
            dest = clean / '.cache/native/downloads' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dest)
        result['native_archives_staged'] = 2
    env = os.environ.copy()
    for key in ['CARGO_TARGET_DIR', 'CARGO_ENCODED_RUSTFLAGS', 'RUSTFLAGS', 'RUSTUP_TOOLCHAIN']:
        env.pop(key, None)
    env['CARGO_HOME'] = str(Path(temp) / 'cargo-home')
    env['CARGO_NET_OFFLINE'] = 'true'
    if args.archive:
        env['ALPHAOS_OFFLINE'] = '1'
    result['temporary_working_directory'] = str(clean)
    for cmd, log in zip(commands, ['prepare.log', 'test.log']):
        with (out / log).open('w') as stream:
            stream.write('$ ' + ' '.join(cmd) + '\n'); stream.flush()
            p = subprocess.run(cmd, cwd=clean, env=env, stdout=stream, stderr=subprocess.STDOUT)
            stream.write(f'\nEXIT={p.returncode}\n')
        result['commands'].append({'command': cmd, 'exit_code': p.returncode, 'log': log})
        if p.returncode:
            break
    else:
        for arch in ['riscv64', 'loongarch64']:
            src = next((clean / 'tests/results').glob(f'*-build-{arch}/result.json'))
            shutil.copy2(src, out / f'{arch}.json')
        metadata = subprocess.check_output(['cargo', 'metadata', '--locked', '--offline', '--format-version', '1'], cwd=clean, env=env, stderr=subprocess.DEVNULL, text=True)
        packages = json.loads(metadata)['packages']
        assert all(Path(pkg['manifest_path']).resolve().is_relative_to(clean.resolve()) for pkg in packages)
        result['package_manifests_inside_clean_repository'] = len(packages)
        result['cargo_registry_cache_created'] = (Path(env['CARGO_HOME']) / 'registry').exists()
        result['cargo_git_cache_created'] = (Path(env['CARGO_HOME']) / 'git').exists()
        result['status'] = 'PASS'
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(result['status'] + ': clean dual-architecture build;', out.relative_to(root))
raise SystemExit(0 if result['status'] == 'PASS' else 1)
