#!/usr/bin/env python3
"""Export S4 sources, compile interface declarations, inventory access sites. Never runs gates."""
import argparse
import datetime as dt
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(8 * 1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()


def save(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n')


def sources():
    raw = subprocess.check_output(['git', 'ls-files', '--cached', '--others',
                                   '--exclude-standard', '-z'], cwd=ROOT)
    return sorted({p for p in raw.decode().split('\0') if p and (ROOT / p).is_file()})


def inventory(names):
    # Conservative lexical inventory, including comments: not an AST coverage proof.
    pattern = re.compile(r'ensure_(?:read|write)(?:_with_lock)?\s*\(|translate_uva_checked\s*\(|'
                         r'copy_(?:out|in)\w*\s*\(|copy_nonoverlapping\s*\(|'
                         r'to_(?:mut|ref)_unchecked\s*\(|from_raw_parts(?:_mut)?\s*\(|'
                         r'\.write(?:_volatile)?\s*\(|get_(?:slice_mut|mut)\s*\(')
    rows = []
    for name in names:
        if not name.startswith('os/src/') or not name.endswith('.rs'):
            continue
        function = None
        for number, line in enumerate((ROOT / name).read_text().splitlines(), 1):
            match = re.search(r'\bfn\s+(\w+)', line)
            if match:
                function = match.group(1)
            if pattern.search(line):
                rows.append(dict(path=name, line=number, enclosing_function_hint=function,
                                 text=line.strip(), status='REVIEW_REQUIRED'))
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--export', action='store_true', help='export nonignored sources to private sandbox')
    args = parser.parse_args()
    out = ROOT / 'tests/results' / dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-prepare')
    out.mkdir(parents=True)
    names = sources()
    before = {n: sha(ROOT / n) for n in names}
    protected = [n for n in ['kernel-rv', 'kernel-la', '.cache/runtime/alphaos-smoke.img'] if (ROOT/n).exists()]
    protected_before = {n: sha(ROOT/n) for n in protected}
    save(out/'source-manifest.json', before)
    save(out/'uaccess-inventory.json', inventory(names))
    result = dict(task='S4-01', scope='INTERFACE_COMPILE_AND_ISOLATION_PREPARATION_ONLY',
                  base_head=subprocess.check_output(['git','rev-parse','HEAD'], cwd=ROOT, text=True).strip(),
                  gates={a: {g: 'NOT_RUN' for g in ['G-B1','G-B2','G-B3']}
                         for a in ['riscv64','loongarch64']}, backend_regression='NOT_RUN',
                  commands=[], status='FAIL')
    command = 'python3 automation/prepare_stage4.py' + (' --export' if args.export else '')
    (out/'README.md').write_text(f'''# S4-01 执行区域

Linux / WSL Bash；需固定 nightly-2025-01-18 Rust 和宿主 cc。

```bash
cd {ROOT}
{command}
```

预期 PREPARED / 0，仅表示接口声明编译与源文件复制/哈希核对完成。
失败退出 1；result.json 保留命令和返回码，compile-*.log 是原始输出。
source-manifest.json 固定当前工作树（含未提交改动），uaccess-inventory.json 是含注释的保守词法清单。
--export 生成私有 sandbox，不共享可写源码/镜像，不复制 .git、依赖缓存或已有产物。
后续依赖/镜像准备见 docs/02；本命令不运行后端或三门槛，不产生任何门槛 PASS。
''')
    try:
        if args.export:
            sandbox = out/'sandbox'
            sandbox.mkdir()
            for name in names:
                src, dst = ROOT/name, sandbox/name
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst, follow_symlinks=True)
                if sha(dst) != before[name]:
                    raise RuntimeError('Export mismatch: '+name)
            result['sandbox'] = str(sandbox.relative_to(ROOT))
        spec = ROOT/'tests/prototypes/s4_interfaces'
        commands = [
            ['rustc', '+nightly-2025-01-18', '--edition=2021', '--crate-type=lib',
             '--emit=metadata', '-Dwarnings', str(spec/'contracts.rs'), '-o', str(out/'contracts.rmeta')],
            ['cc', '-std=c11', '-Wall', '-Wextra', '-Werror', '-fsyntax-only', '-x', 'c', str(spec/'backend.h')],
        ]
        for i, cmd in enumerate(commands):
            with (out/f'compile-{i}.log').open('w') as log:
                p = subprocess.run(cmd, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
            result['commands'].append(dict(argv=cmd, exit_code=p.returncode))
            if p.returncode:
                raise RuntimeError(f'Interface compile failed: {i}')
        result['status'] = 'PREPARED'
    except Exception as exc:
        result['failure'] = f'{type(exc).__name__}: {exc}'
    after = {n: sha(ROOT/n) if (ROOT/n).is_file() else None for n in names}
    result['source_unchanged'] = before == after
    result['protected_before'] = protected_before
    result['protected_after'] = {n: sha(ROOT/n) if (ROOT/n).is_file() else None for n in protected}
    if not result['source_unchanged'] or protected_before != result['protected_after']:
        result['status'] = 'FAIL'
    save(out/'result.json', result)
    print(f"{result['status']}: S4 interface preparation; {out.relative_to(ROOT)}")
    return 0 if result['status'] == 'PREPARED' else 1


if __name__ == '__main__':
    raise SystemExit(main())
