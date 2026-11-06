#!/usr/bin/env python3
"""Build and execute S4 coordination Rust code; does not run HAL/VM/backend gates."""
from pathlib import Path
import datetime as dt
import hashlib
import json
import platform
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    digest = hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda: stream.read(8 * 1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def main():
    out = ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-runtime')
    out.mkdir(parents=True)
    sources = [str(p.relative_to(ROOT)) for p in sorted((ROOT/'tests/prototypes/s4_runtime').glob('*.rs'))]
    sources.append('automation/check_stage4_runtime.py')
    tracked = subprocess.check_output(['git','ls-files','-z','os','hal','third_party'], cwd=ROOT).decode().split('\0')
    protected = [n for n in tracked if n and (ROOT/n).is_file()]
    protected += [n for n in ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img'] if (ROOT/n).exists()]
    before = {n: sha(ROOT/n) for n in protected}
    result = dict(task='S4-02-foundation', status='FAIL', environment=platform.platform(),
                  base_head=subprocess.check_output(['git','rev-parse','HEAD'], cwd=ROOT, text=True).strip(),
                  source_sha256={n: sha(ROOT/n) for n in sources}, commands=[],
                  scope='EXECUTABLE_RUST_HOST_INTERLEAVING_AND_ALLOCATION_FAILURE_TESTS_PLUS_CROSS_BUILD',
                  gates={a:{g:'NOT_RUN' for g in ['G-B1','G-B2','G-B3']} for a in ['riscv64','loongarch64']},
                  backend_regression='NOT_RUN')
    (out/'README.md').write_text(f'''# S4-02 基础实现验证

执行区域：Linux/WSL Bash，固定 nightly-2025-01-18 和双架构 Rust target。

```bash
cd {ROOT}
python3 automation/check_stage4_runtime.py
```

预期 PASS / 0；宿主实际执行 Rust 库的并发/取消/预算/真实分配失败测试，
并为 RV64/LA64 编译同一 no_std 源文件（非 QEMU）。完整命令、退出码、环境、输入哈希在 result.json；
command-*.log 为原始输出，产物全在本目录。单命令超时60秒。
这不是有界模型，也没有执行生产 trap/IRQ/HAL/VM/后端。三门槛全部 NOT_RUN。
生产 os/hal/third_party 源码、现有内核产物、锁定基盘前后指纹在 protected.json。
''')
    library = out/'libs4_runtime.rlib'
    binary = out/'runtime-tests'
    commands = [
        ['rustc','+nightly-2025-01-18','-vV'],
        ['rustc','+nightly-2025-01-18','--edition=2021','--crate-name','s4_runtime','--crate-type','lib',
         '-Dwarnings','-Dmust_not_suspend','tests/prototypes/s4_runtime/lib.rs','-o',str(library)],
        ['rustc','+nightly-2025-01-18','--edition=2021','--test','-Dwarnings','-Dmust_not_suspend',
         'tests/prototypes/s4_runtime/runtime_tests.rs','--extern',f's4_runtime={library}','-o',str(binary)],
        [str(binary),'--test-threads=1'],
    ]
    for target in ['riscv64gc-unknown-none-elf','loongarch64-unknown-none']:
        commands.append(['rustc','+nightly-2025-01-18','--edition=2021','--crate-name','s4_runtime',
                         '--crate-type','lib','-Dwarnings','-Dmust_not_suspend','--target',target,
                         'tests/prototypes/s4_runtime/lib.rs','-o',str(out/f'{target}.rlib')])
    try:
        for i, cmd in enumerate(commands):
            logfile = out/f'command-{i}.log'
            record = dict(argv=cmd, cwd=str(ROOT), log=str(logfile.relative_to(ROOT)))
            result['commands'].append(record)
            with logfile.open('w') as log:
                completed = subprocess.run(cmd, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT, timeout=60)
            record['exit_code'] = completed.returncode
            if completed.returncode:
                raise RuntimeError(f'command {i} failed: {completed.returncode}')
            if i == 3:
                summary = re.search(r'test result: ok\. (\d+) passed; (\d+) failed', logfile.read_text())
                if not summary:
                    raise RuntimeError('missing host test summary')
                result['host_tests'] = {'passed': int(summary[1]), 'failed': int(summary[2])}
        result['status'] = 'PASS'
    except Exception as exc:
        result['failure'] = f'{type(exc).__name__}: {exc}'
    after = {n: sha(ROOT/n) if (ROOT/n).is_file() else None for n in protected}
    result['production_unchanged'] = before == after
    if before != after:
        result['status'] = 'FAIL'
    (out/'protected.json').write_text(json.dumps(dict(before=before, after=after), indent=2)+'\n')
    (out/'result.json').write_text(json.dumps(result, ensure_ascii=False, indent=2)+'\n')
    print(f"{result['status']}: S4 executable Rust foundation; {out.relative_to(ROOT)}")
    return 0 if result['status'] == 'PASS' else 1


if __name__ == '__main__':
    raise SystemExit(main())
