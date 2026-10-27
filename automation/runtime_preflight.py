#!/usr/bin/env python3
"""Check that locked QEMU profiles can load resources while guest CPUs stay paused."""
from pathlib import Path
import datetime
import json
import shlex
import subprocess
import sys
root = Path(__file__).resolve().parents[1]
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-runtime-preflight')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

终端：Linux / WSL Bash；前置条件：make all 与 make prepare-runtime 已完成，固定两架构 QEMU 可用。

```bash
cd {root}
python3 automation/runtime_preflight.py
```

预期：两架构命令保持暂停 2 秒，脚本输出 PASS: paused QEMU resource preflight，退出 0。
本目录 result.json 和两份串口/诊断日志记录真实结果。额外的 -S 使 guest CPU 始终暂停；本检查只证明命令/ELF/镜像/固件能被 QEMU 接受，不表示内核启动或用户态通过。
''')
rows = []
for arch in ['riscv64', 'loongarch64']:
    plan = subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'plan', '--arch', arch], capture_output=True, text=True)
    if plan.returncode:
        rows.append({'architecture': arch, 'status': 'FAIL', 'error': plan.stderr})
        continue
    cmd = shlex.split(plan.stdout.splitlines()[0]) + ['-S']
    with (out / f'{arch}.log').open('w') as stream:
        p = subprocess.Popen(cmd, cwd=root, stdout=stream, stderr=subprocess.STDOUT)
        paused = False
        try:
            p.wait(timeout=2)
        except subprocess.TimeoutExpired:
            paused = True
            p.terminate()
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                p.kill(); p.wait()
    rows.append({'architecture': arch, 'status': 'CONFIG_ACCEPTED' if paused else 'FAIL',
                 'command': cmd, 'exit_code_after_termination': p.returncode,
                 'guest_cpu_paused': True, 'runtime_tested': False})
ok = all(r['status'] == 'CONFIG_ACCEPTED' for r in rows)
(out / 'result.json').write_text(json.dumps({'status': 'PASS' if ok else 'FAIL', 'profiles': rows}, indent=2) + '\n')
print(('PASS' if ok else 'FAIL') + ': paused QEMU resource preflight;', out.relative_to(root))
raise SystemExit(0 if ok else 1)
