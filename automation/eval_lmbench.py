#!/usr/bin/env python3
"""Run official OS COMP lmbench benchmark on AlphaOS via real serial console and QMP."""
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
parser.add_argument('--case', default='all',
                    help='Specific lmbench subtest (e.g. lat_syscall, lat_pipe, lat_ctx, lat_proc, or all)')
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-lmbench-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_lmbench.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP lmbench 性能评测 ({arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `metrics.json`: lmbench 详细测试数据与各项指标
- `result.json`: 评测总体状态与环境元数据
''')

result = {
    'status': 'FAIL',
    'suite': 'oscomp-lmbench-musl',
    'architecture': arch,
    'case': args.case,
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

def is_float(x):
    try:
        float(x)
        return True
    except ValueError:
        return False

def to_int(x):
    try:
        return int(x)
    except ValueError:
        return -1

def parse_lmbench(output):
    """Parse lmbench raw output matching official judge_lmbench-musl.py."""
    # Strip kernel log tags and messages: [ INFO] ... or [ WARN] ...
    cleaned = re.sub(r'\[\s*(?:INFO|WARN|ERROR|DEBUG|TRACE)\].*?(?:\r?\n|$)', '\n', output)

    res = {}
    units = ("microseconds", "KB/sec", "MB/sec")
    lst = ["lat_mmap:(microseconds)", "bw_file_rd io_only", "bw_file_rd open2close", "bw_mmap_rd mmap_only", "bw_mmap_rd open2close"]
    lst_cnt = 0
    ctx = (2, 4, 8, 16, 24, 32, 64, 96)
    stat = 0
    for line in cleaned.splitlines():
        line_clean = line.strip()
        if not line_clean:
            continue
        sep = line_clean.split()
        if "latency measurements" in line_clean:
            stat = 1
        if "context switch overhead" in line_clean:
            stat = 2
        # Parse standard latency/bandwidth: "Simple syscall: 9.25013 microseconds"
        if len(sep) >= 3 and sep[-1] in units and is_float(sep[-2]):
            name = ' '.join(sep[:-2]).rstrip(':')
            res[f"{name} ({sep[-1]})"] = float(sep[-2])
        # Parse filesystem latency: "0k      30      24573    30703"
        if len(sep) == 4 and sep[0].endswith('k') and sep[0][:-1].isdigit():
            res[f"fs latency {sep[0]} create"] = to_int(sep[2])
            res[f"fs latency {sep[0]} remove"] = to_int(sep[3])
        # Parse 2-number pairs: context switch or bandwidth/mmap
        if len(sep) == 2 and is_float(sep[0]) and is_float(sep[1]):
            val0 = float(sep[0])
            if val0 in ctx or int(val0) in ctx:
                res[f"context switch {int(val0)} (microseconds)"] = float(sep[1])
            else:
                if lst_cnt < len(lst):
                    res[lst[lst_cnt]] = float(sep[1])
                lst_cnt += 1

    # Fallback/robust parsing for filesystem latency if lines were split
    fs_matches = re.findall(r'(\b\d+k\b)\s+(\d+)\s+(\d+)\s+(\d+)', cleaned)
    for k_size, _n, create_lat, remove_lat in fs_matches:
        if f"fs latency {k_size} create" not in res:
            res[f"fs latency {k_size} create"] = int(create_lat)
            res[f"fs latency {k_size} remove"] = int(remove_lat)

    return res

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

        # 2. Setup library symlinks and busybox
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
                f'{bb} mkdir -p /var/tmp /tmp',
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
                f'{bb} mkdir -p /var/tmp /tmp',
                f'cd /loongarch/musl',
            ]

        for sc in setup_cmds:
            proc.stdin.write(f'{sc}\n'.encode())
        proc.stdin.flush()
        wait_for(lambda t: re.search(r'/(?:riscv|loongarch)/musl #\s*$', t) is not None, 15)

        # 3. Run lmbench
        marker = 'LMBENCH_SUITE_DONE'
        if args.case == 'all':
            script_cmd = f'./busybox sh lmbench_testcode.sh; rc=$?; printf "\\n%s:%s\\n" "{marker}" "$rc"\n'
        elif args.case == 'lat_syscall':
            script_cmd = (
                f'echo latency measurements\n'
                f'./lmbench_all lat_syscall -P 1 null\n'
                f'./lmbench_all lat_syscall -P 1 read\n'
                f'./lmbench_all lat_syscall -P 1 write\n'
                f'./busybox mkdir -p /var/tmp\n'
                f'./busybox touch /var/tmp/lmbench\n'
                f'./lmbench_all lat_syscall -P 1 stat /var/tmp/lmbench\n'
                f'./lmbench_all lat_syscall -P 1 fstat /var/tmp/lmbench\n'
                f'./lmbench_all lat_syscall -P 1 open /var/tmp/lmbench\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )
        elif args.case == 'lat_pipe':
            script_cmd = (
                f'echo latency measurements\n'
                f'./lmbench_all lat_pipe -P 1\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )
        elif args.case == 'lat_ctx':
            script_cmd = (
                f'echo context switch overhead\n'
                f'./lmbench_all lat_ctx -P 1 -s 32 2 4 8 16 24 32 64 96\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )
        elif args.case == 'lat_proc':
            script_cmd = (
                f'echo latency measurements\n'
                f'./lmbench_all lat_proc -P 1 fork\n'
                f'./lmbench_all lat_proc -P 1 exec\n'
                f'cp hello /tmp 2>/dev/null || true\n'
                f'./lmbench_all lat_proc -P 1 shell\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )
        elif args.case == 'lat_fs':
            script_cmd = (
                f'./busybox mkdir -p /var/tmp\n'
                f'echo file system latency\n'
                f'./lmbench_all lat_fs /var/tmp\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )
        else:
            script_cmd = (
                f'./busybox mkdir -p /var/tmp\n'
                f'./lmbench_all {args.case}\n'
                f'printf "\\n%s:0\\n" "{marker}"\n'
            )

        start = len(raw)
        proc.stdin.write(script_cmd.encode())
        proc.stdin.flush()

        wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(marker) + r':-?[0-9]+\n', t) is not None, args.test_timeout)
        script_output = plain(raw[start:])

        # 4. Parse lmbench metrics
        metrics = parse_lmbench(script_output)
        result['metrics'] = metrics
        (out / 'metrics.json').write_text(json.dumps(metrics, indent=2))

        if len(metrics) > 0:
            result['status'] = 'PASS'
        else:
            result['status'] = 'FAIL'
            result['failure'] = 'No lmbench metrics found in output'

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
