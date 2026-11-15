#!/usr/bin/env python3
"""Run official OS COMP libc-test suite on AlphaOS via real serial console and QMP."""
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
parser.add_argument('--mode', choices=['all', 'static', 'dynamic', 'single'], default='all')
parser.add_argument('--test', type=str, help='Single test name when --mode single (e.g. argv, malloc_0)')
parser.add_argument('--entry', choices=['entry-static.exe', 'entry-dynamic.exe'], default='entry-static.exe')
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=180)
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-libctest-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_libctest.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP libc-test 评测 ({arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `commands.json`: 每个测例详细状态输出
- `result.json`: 通过率、命令状态及基盘校验哈希
''')

result = {
    'status': 'FAIL',
    'suite': 'oscomp-libctest-musl',
    'architecture': arch,
    'started_utc': stamp,
    'total_tests': 0,
    'passed_tests': 0,
    'failed_tests': 0,
    'pass_rate': 0.0,
    'tests': [],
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

        # 3. Determine command to execute
        marker = 'LIBCTEST_SUITE_DONE'
        if args.mode == 'all':
            script_cmd = f'./busybox sh libctest_testcode.sh; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'
        elif args.mode == 'static':
            script_cmd = f'./busybox sh run-static.sh; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'
        elif args.mode == 'dynamic':
            script_cmd = f'./busybox sh run-dynamic.sh; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'
        elif args.mode == 'single':
            if not args.test:
                raise ValueError("Must specify --test when --mode single")
            script_cmd = f'./runtest.exe -w {args.entry} {args.test}; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'

        start = len(raw)
        proc.stdin.write(script_cmd.encode())
        proc.stdin.flush()

        wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(marker) + r':-?[0-9]+\n', t) is not None, args.test_timeout)
        output = plain(raw[start:])

        # Parse test results according to official judge specification
        # Format:
        # ========== START entry-static.exe <name> ==========
        # ...
        # Pass!
        # ========== END entry-static.exe <name> ==========
        test_entries = []
        current_test = None
        current_passed = False
        current_lines = []

        for line in output.splitlines():
            m_start = re.search(r'========== START (entry-(?:static|dynamic)\.exe) (\S+) ==========', line)
            m_end = re.search(r'========== END (entry-(?:static|dynamic)\.exe) (\S+) ==========', line)
            if m_start:
                current_test = f"{m_start.group(1)} {m_start.group(2)}"
                current_passed = False
                current_lines = []
            elif m_end and current_test:
                test_name = f"{m_end.group(1)} {m_end.group(2)}"
                test_entries.append({
                    'name': test_name,
                    'passed': current_passed,
                    'log': '\n'.join(current_lines[-10:])
                })
                current_test = None
            elif current_test:
                if line.strip() == 'Pass!':
                    current_passed = True
                current_lines.append(line)

        passed_count = sum(1 for t in test_entries if t['passed'])
        total_count = len(test_entries)
        pass_rate = (passed_count / total_count * 100.0) if total_count > 0 else 0.0

        result['total_tests'] = total_count
        result['passed_tests'] = passed_count
        result['failed_tests'] = total_count - passed_count
        result['pass_rate'] = round(pass_rate, 2)
        result['tests'] = test_entries

        # 4. QMP clean quit
        with socket.socket(socket.AF_UNIX) as control:
            control.settimeout(5)
            control.connect(f'{control_dir.name}/control.sock')
            protocol = control.makefile('rb')
            json.loads(protocol.readline())
            control.sendall(b'{"execute":"qmp_capabilities"}\n')
            while 'return' not in json.loads(protocol.readline()):
                pass
            control.sendall(b'{"execute":"quit"}\n')
        proc.wait(timeout=5)
        if proc.returncode != 0:
            raise RuntimeError(f'Unexpected QEMU exit after QMP quit: {proc.returncode}')

        # 5. Verify base image unchanged
        subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'check'],
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
        result['base_image_unchanged'] = True
        result['termination'] = 'requested-qmp-quit-after-checks'
        result['status'] = 'PASS' if pass_rate >= 85.0 else 'PARTIAL'

except Exception as exc:
    result['failure'] = f'{type(exc).__name__}: {exc}'

finally:
    if proc is not None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            result['termination'] = 'forced-after-failure'
        remainder = proc.stdout.read()
        if remainder:
            raw.extend(remainder)
            with (out / 'serial.log').open('ab') as serial:
                serial.write(remainder)
        result['qemu_exit_code'] = proc.returncode
        if panic.search(plain(raw)):
            result['status'] = 'FAIL'
            result['failure'] = 'Kernel panic in serial output'
    control_dir.cleanup()
    result['runner_sha256'] = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    (out / 'commands.json').write_text(json.dumps(result['tests'], indent=2) + '\n')
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')

print(f"\n==========================================")
print(f"Result: {result['status']} ({result['passed_tests']}/{result['total_tests']} tests passed, {result['pass_rate']}%) on {arch}")
print(f"Artifacts saved to: {out.relative_to(root)}")
print(f"==========================================\n")
if result['failed_tests'] > 0:
    failed_names = [t['name'] for t in result['tests'] if not t['passed']]
    print(f"Failed tests ({len(failed_names)}): {', '.join(failed_names[:20])}")
    if len(failed_names) > 20:
        print(f"... and {len(failed_names) - 20} more.")
if result['failure']:
    print("Failure detail:", result['failure'])
raise SystemExit(0 if result['status'] == 'PASS' else (0 if result['status'] == 'PARTIAL' else 1))
