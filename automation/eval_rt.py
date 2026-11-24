#!/usr/bin/env python3
"""Run official OS COMP cyclictest (rt-tests) and libc-bench on AlphaOS via real serial console and QMP."""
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
parser.add_argument('--suite', choices=['cyclictest', 'libcbench', 'all'], default='cyclictest')
parser.add_argument('--libc', choices=['musl', 'glibc'], default='musl')
parser.add_argument('--cpus', type=int, default=1)
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=240)
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-rt-{args.suite}-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_rt.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP 实时性与运行时基准评测 ({args.suite}, {arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `metrics.json`: cyclictest / libc-bench 详细指标
- `result.json`: 评测总体状态与环境元数据
''')

result = {
    'status': 'FAIL',
    'suite': f'oscomp-rt-{args.suite}-{args.libc}',
    'architecture': arch,
    'cpus': args.cpus,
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

def parse_cyclictest(output):
    cases = {}
    metrics = {}
    row_pattern = re.compile(
        r'T:\s*(\d+)\s*\(\s*\d+\)\s*P:\s*\d+\s*I:\s*\d+\s*'
        r'C:\s*(\d+)\s*Min:\s*(-?\d+)\s*Act:\s*-?\d+\s*Avg:\s*(-?\d+)\s*Max:\s*(-?\d+)'
    )
    for load in ('NO_STRESS', 'STRESS'):
        for count in (1, 8):
            name = f'{load}_P{count}'
            block = re.search(
                rf'^====== cyclictest {name} begin ======$'
                rf'(.*?)^====== cyclictest {name} end: (\w+) ======$', output, re.M | re.S
            )
            rows = []
            if block:
                for match in row_pattern.finditer(block[1]):
                    thread, samples, minimum, average, maximum = map(int, match.groups())
                    rows.append(dict(thread=thread, samples=samples, min_us=minimum, avg_us=average, max_us=maximum))
            passed = bool(block and block[2] == 'success'
                          and sorted(row['thread'] for row in rows) == list(range(count))
                          and all(row['samples'] > 0 for row in rows))
            cases[name] = dict(status='PASS' if passed else 'FAIL', threads=rows,
                               samples=sum(row['samples'] for row in rows),
                               guest_status=block[2] if block else 'incomplete')
            if passed:
                # Keep the historical mean-of-thread-maxima metric for previous consumers.
                metrics[f'cyclictest {name} (microseconds)'] = round(sum(r['max_us'] for r in rows) / count, 2)
    if re.search(r'^====== kill hackbench: success ======$', output, re.M):
        metrics['cyclictest kill_hackbench'] = 1
    return cases, metrics

def parse_libcbench(output):
    cleaned = re.sub(r'\[\s*(?:INFO|WARN|ERROR|DEBUG|TRACE)\].*?(?:\r?\n|$)', '\n', output)
    ans = {}
    cur = ''
    for line in cleaned.splitlines():
        s = line.strip()
        if s.startswith('b_'):
            cur = s
        elif cur and s.startswith('time:'):
            m = re.search(r'time:\s*([\d.]+)', s)
            if m:
                ans[f'libcbench {cur} (seconds)'] = float(m.group(1))
            cur = ''
    return ans

proc = None
control_dir = tempfile.TemporaryDirectory(prefix='alphaos-qmp-')

try:
    plan = subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'plan', '--arch', arch],
                          capture_output=True, text=True, check=True)
    command = shlex.split(plan.stdout.splitlines()[0])
    if '-smp' in command:
        command[command.index('-smp') + 1] = str(args.cpus)
    command += ['-qmp', f'unix:{control_dir.name}/control.sock,server=on,wait=off']
    result['command'] = command

    kernel = root / ('kernel-rv' if arch == 'riscv64' else 'kernel-la')
    result['kernel_sha256'] = hashlib.sha256(kernel.read_bytes()).hexdigest()
    result['base_head'] = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() if (root / '.git').exists() else None

    boot_started = time.monotonic()
    result['milestone_s'] = {}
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
                        if b'=' in data:
                            for event in re.findall(r'^====== (.+?) ======$', plain(raw[-4096:]), re.M):
                                result['milestone_s'].setdefault(event, round(time.monotonic() - boot_started, 3))
            raise TimeoutError('Timed out waiting for serial output')

        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)

        platform = 'riscv' if arch == 'riscv64' else 'loongarch'
        bb = f'/sdcard/{platform}/musl/busybox'
        guest_dir = f'/{platform}/{args.libc}'
        setup_cmds = [f'{bb} --install -s /bin', f'{bb} mkdir -p /lib /lib64 /var/tmp /tmp']
        if args.libc == 'glibc':
            loader = 'ld-linux-riscv64-lp64d.so.1' if arch == 'riscv64' else 'ld-linux-loongarch-lp64d.so.1'
            for lib_dir in ('/lib', '/lib64'):
                setup_cmds.append(f'{bb} ln -sf {guest_dir}/lib/{loader} {lib_dir}/{loader}')
            setup_cmds.append(f'export LD_LIBRARY_PATH={guest_dir}/lib')
        else:
            loaders = (['/lib/ld-musl-riscv64-sf.so.1', '/lib/ld-musl-riscv64.so.1'] if arch == 'riscv64'
                       else ['/lib/ld-musl-loongarch64-lp64d.so.1', '/lib64/ld-musl-loongarch-lp64d.so.1'])
            setup_cmds.extend(f'{bb} ln -sf {guest_dir}/lib/libc.so {loader}' for loader in loaders)
        setup_cmds.append(f'cd {guest_dir}')

        for sc in setup_cmds:
            proc.stdin.write(f'{sc}\n'.encode())
        proc.stdin.flush()
        wait_for(lambda t: re.search(rf'{guest_dir} #\s*$', t) is not None, 15)

        marker = 'RT_SUITE_DONE'
        cmds = []
        if args.suite in ('cyclictest', 'all'):
            cmds.append('./busybox sh cyclictest_testcode.sh')
        if args.suite in ('libcbench', 'all'):
            cmds.append('./busybox sh libcbench_testcode.sh')
        full_cmd = 'rc=0; ' + '; '.join(f'{cmd} || rc=$?' for cmd in cmds)
        full_cmd += f'; printf "\\n%s:%s\\n" "{marker}" "$rc"'

        proc.stdin.write(f'{full_cmd}\n'.encode())
        proc.stdin.flush()

        text = wait_for(lambda t: re.search(rf'(?:^|\n){marker}:(\d+)(?:\n|$)', t) is not None, args.test_timeout)

        failures = []
        result['guest_exit'] = int(re.search(rf'^{marker}:(\d+)$', text, re.M)[1])
        if result['guest_exit']:
            failures.append(f"guest script returned {result['guest_exit']}")
        if args.suite in ('cyclictest', 'all'):
            cases, metrics = parse_cyclictest(text)
            result['cases'] = cases
            result['metrics'].update(metrics)
            failures.extend(name for name, case in cases.items() if case['status'] != 'PASS')
            if 'cyclictest kill_hackbench' not in metrics:
                failures.append('hackbench cleanup')
        if args.suite in ('libcbench', 'all'):
            metrics = parse_libcbench(text)
            result['metrics'].update(metrics)
            if not metrics:
                failures.append('missing libc-bench metrics')
        if failures:
            result['failure'] = ', '.join(failures)
        else:
            result['status'] = 'PASS'

        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as qmp:
                qmp.settimeout(5)
                qmp.connect(f'{control_dir.name}/control.sock')
                qmp.recv(4096)
                qmp.sendall(b'{"execute":"qmp_capabilities"}\n')
                qmp.recv(4096)
                qmp.sendall(b'{"execute":"quit"}\n')
                qmp.recv(4096)
            proc.wait(timeout=5)
            result['qemu_exit_code'] = proc.returncode
            result['termination'] = 'clean'
        except Exception:
            proc.terminate()
            proc.wait(timeout=5)
            result['qemu_exit_code'] = proc.returncode
            result['termination'] = 'terminated'

except Exception as e:
    result['status'] = 'FAIL'
    if args.suite in ('cyclictest', 'all') and 'cases' not in result:
        cases, metrics = parse_cyclictest(plain(raw))
        result['cases'] = cases
        result['metrics'].update(metrics)
    result['failure'] = f'{type(e).__name__}: {e}'
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        result['qemu_exit_code'] = proc.returncode
        result['termination'] = 'terminated'
finally:
    control_dir.cleanup()

(out / 'metrics.json').write_text(json.dumps(result['metrics'], indent=2) + '\n')
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(json.dumps(result, indent=2))
sys.exit(0 if result['status'] == 'PASS' else 1)
