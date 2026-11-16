#!/usr/bin/env python3
"""Run official OS COMP UnixBench benchmark on AlphaOS via real serial console and QMP."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import re
import selectors
import shlex
import socket
import subprocess
import sys
import tempfile
import time

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--arch', choices=['riscv64', 'loongarch64'], default='riscv64')
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=600)
parser.add_argument('--mode', choices=['core', 'all'], default='core',
                    help='Run core OS benchmarks (syscall, pipe, context, spawn, execl, shell) or all')
parser.add_argument('--duration', type=int, default=5,
                    help='Duration per benchmark in core mode (seconds)')
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-unixbench-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_unixbench.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP UnixBench 性能评测 ({arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `metrics.json`: UnixBench 单项得分与指标
- `result.json`: 评测总体状态与环境元数据
''')

result = {
    'status': 'FAIL',
    'suite': 'oscomp-unixbench-musl',
    'architecture': arch,
    'mode': args.mode,
    'started_utc': stamp,
    'metrics': {},
    'failure': None,
    'qemu_exit_code': None,
    'termination': None,
    'runtime_lock_sha256': hashlib.sha256((root / 'tests/runtime.lock.json').read_bytes()).hexdigest(),
}

raw = bytearray()
ansi = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')
panic = re.compile(r'\bpanicked\b|\bKERNEL_PANIC\b|\bkernel panic\b|\bunhandled (?:trap|exception)\b', re.I)

def plain(data):
    return ansi.sub(b'', data).decode(errors='replace').replace('\r', '')

def parse_unixbench(text):
    metrics = {}
    pattern = re.compile(r'Unixbench\s+([A-Z0-9_]+)\s+test\(([^)]+)\):\s+([0-9.]+)')
    for line in text.splitlines():
        m = pattern.search(line)
        if m:
            name, unit, val = m.group(1), m.group(2), float(m.group(3))
            metrics[name] = {
                'value': val,
                'unit': unit,
                'raw': line.strip()
            }
        elif "COUNT|" in line:
            # direct count fallback if awk failed
            parts = line.split("|")
            for i, p in enumerate(parts):
                if "COUNT" in p and i + 1 < len(parts):
                    try:
                        metrics[f"COUNT_{len(metrics)}"] = {
                            'value': float(parts[i+1]),
                            'unit': 'count',
                            'raw': line.strip()
                        }
                    except ValueError:
                        pass
    return metrics

proc = None
control_dir = tempfile.TemporaryDirectory(prefix='alphaos-qmp-')

try:
    plan = subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'plan', '--arch', arch],
                          capture_output=True, text=True, check=True)
    command = shlex.split(plan.stdout.splitlines()[0])
    command += ['-qmp', f'unix:{control_dir.name}/control.sock,server=on,wait=off']
    result['command'] = command

    kernel = root / ('kernel-rv' if arch == 'riscv64' else 'kernel-la')
    result['kernel_sha256'] = hashlib.sha256(kernel.read_bytes()).hexdigest()
    result['base_head'] = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() if (root / '.git').exists() else None

    proc = subprocess.Popen(command, cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, bufsize=0)
    selector = selectors.DefaultSelector()
    selector.register(proc.stdout, selectors.EVENT_READ)

    with (out / 'serial.log').open('wb') as serial:
        def wait_for(predicate, timeout):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                text = plain(raw)
                if panic.search(text):
                    raise RuntimeError('Kernel panic or unhandled exception in serial log')
                if predicate(text):
                    return text
                if proc.poll() is not None:
                    raise RuntimeError(f'QEMU exited unexpectedly ({proc.returncode})')
                for key, _ in selector.select(min(0.2, max(0, deadline - time.monotonic()))):
                    data = os.read(key.fileobj.fileno(), 65536)
                    if data:
                        raw.extend(data)
                        serial.write(data)
                        serial.flush()
            raise TimeoutError('Timed out waiting for serial output')

        # 1. Wait for boot to guest shell
        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)

        # 2. Setup library symlinks and busybox --install
        if arch == 'riscv64':
            bb = '/sdcard/riscv/musl/busybox'
            setup_cmds = [
                f'{bb} --install -s /bin',
                f'{bb} ln -s /riscv/glibc/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64d.so.1',
                f'{bb} ln -s /riscv/glibc/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64.so.1',
                f'{bb} ln -s /riscv/glibc/lib/libc.so /lib/libc.so.6',
                f'{bb} ln -s /riscv/glibc/lib/libm.so /lib/libm.so.6',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64-sf.so.1',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64.so.1',
                f'cd /riscv/musl',
            ]
        else:
            bb = '/sdcard/loongarch/musl/busybox'
            setup_cmds = [
                f'{bb} --install -s /bin',
                f'{bb} mkdir -p /lib64 /usr/lib64',
                f'{bb} ln -s /loongarch/glibc/lib/ld-linux-loongarch-lp64d.so.1 /lib64/ld-linux-loongarch-lp64d.so.1',
                f'{bb} ln -s /loongarch/glibc/lib/libc.so.6 /lib64/libc.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libm.so.6 /lib64/libm.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libc.so.6 /usr/lib64/libc.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libm.so.6 /usr/lib64/libm.so.6',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib/ld-musl-loongarch64-lp64d.so.1',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib64/ld-musl-loongarch-lp64d.so.1',
                f'cd /loongarch/musl',
            ]

        for sc in setup_cmds:
            proc.stdin.write(f'{sc}\n'.encode())
        proc.stdin.flush()
        time.sleep(0.5)

        # 3. Run UnixBench
        marker = 'UNIXBENCH_SUITE_DONE'
        dur = args.duration
        if args.mode == 'core':
            # Run core OS benchmark suite
            cmds = [
                f'./dhry2reg {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench DHRY2 test(lps): "$0}}\'',
                f'./syscall {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench SYSCALL test(lps): "$0}}\'',
                f'./context1 {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox tail -n1 | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench CONTEXT test(lps): "$0}}\'',
                f'./pipe {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench PIPE test(lps): "$0}}\'',
                f'./spawn {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench SPAWN test(lps): "$0}}\'',
                f'UB_BINDIR=./ ./execl {dur} | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench EXECL test(lps): "$0}}\'',
                f'./fstime -w -t {dur} -b 1024 -m 500 | ./busybox grep -o "WRITE COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench FS_WRITE_MIDDLE test(KBps): "$0}}\'',
                f'./fstime -r -t {dur} -b 1024 -m 500 | ./busybox grep -o "READ COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench FS_READ_MIDDLE test(KBps): "$0}}\'',
                f'./looper {dur} ./multi.sh 1 | ./busybox grep -o "COUNT|[[:digit:]]\\+|" | ./busybox grep -o "[[:digit:]]\\+" | ./busybox awk \'{{print "Unixbench SHELL1 test(lpm): "$0}}\'',
                f'printf "\\n%s:0\\n" "{marker}"',
            ]
            script_cmd = '\n'.join(cmds) + '\n'
        else:
            script_cmd = f'./busybox sh unixbench_testcode.sh; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'

        start = len(raw)
        proc.stdin.write(script_cmd.encode())
        proc.stdin.flush()

        wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(marker) + r':-?[0-9]+\n', t) is not None, args.test_timeout)
        script_output = plain(raw[start:])

        # 4. Parse UnixBench metrics
        metrics = parse_unixbench(script_output)
        result['metrics'] = metrics
        (out / 'metrics.json').write_text(json.dumps(metrics, indent=2))

        if len(metrics) > 0:
            result['status'] = 'PASS'
        else:
            result['status'] = 'FAIL'
            result['failure'] = 'No UnixBench metrics found in output'

        # 5. Clean guest shutdown via QMP
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(f'{control_dir.name}/control.sock')
        with sock:
            sf = sock.makefile('rw', encoding='utf-8')
            json.loads(sf.readline())
            sf.write('{"execute": "qmp_capabilities"}\n')
            sf.flush()
            json.loads(sf.readline())
            sf.write('{"execute": "quit"}\n')
            sf.flush()
            json.loads(sf.readline())

        proc.wait(timeout=15)
        result['qemu_exit_code'] = proc.returncode
        result['termination'] = 'clean'

except Exception as err:
    result['failure'] = str(err)
    if proc and proc.poll() is None:
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
finally:
    control_dir.cleanup()
    (out / 'result.json').write_text(json.dumps(result, indent=2))

print(json.dumps(result, indent=2))
sys.exit(0 if result['status'] == 'PASS' else 1)
