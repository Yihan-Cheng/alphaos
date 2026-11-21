#!/usr/bin/env python3
"""Run official OS COMP netperf and iperf3 network benchmarks on AlphaOS via real serial console and QMP."""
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
parser.add_argument('--suite', choices=['netperf', 'iperf', 'all'], default='all')
parser.add_argument('--cpus', type=int, default=1)
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=240)
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-net-{args.suite}-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_net.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP 网络性能评测 ({args.suite}, {arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `metrics.json`: netperf / iperf3 详细测试指标
- `result.json`: 评测总体状态与环境元数据
''')

result = {
    'status': 'FAIL',
    'suite': f'oscomp-net-{args.suite}-musl',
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

def is_int(s):
    try:
        int(s)
        return True
    except ValueError:
        return False

def parse_netperf(output):
    cleaned = re.sub(r'\[\s*(?:INFO|WARN|ERROR|DEBUG|TRACE)\].*?(?:\r?\n|$)', '\n', output)
    ans = {}
    key = ''
    for line in cleaned.splitlines():
        if '====== netperf UDP_STREAM begin ======' in line:
            key = 'netperf UDP_STREAM'
        elif '====== netperf TCP_STREAM begin ======' in line:
            key = 'netperf TCP_STREAM'
        elif '====== netperf UDP_RR begin ======' in line:
            key = 'netperf UDP_RR'
        elif '====== netperf TCP_RR begin ======' in line:
            key = 'netperf TCP_RR'
        elif '====== netperf TCP_CRR begin ======' in line:
            key = 'netperf TCP_CRR'
        if not key:
            continue
        res = line.strip().split()
        if (len(res) == 5 or len(res) == 6) and is_int(res[0]):
            try:
                val = float(res[-1])
            except ValueError:
                continue
            if len(res) == 5:
                ans[key + ' (Throughput 10^6bits/sec)'] = val
            else:
                ans[key + ' (Trans. Rate/sec)'] = val
            key = ''
    return ans

def parse_iperf(output):
    cleaned = re.sub(r'\[\s*(?:INFO|WARN|ERROR|DEBUG|TRACE)\].*?(?:\r?\n|$)', '\n', output)
    pat = re.compile(r'^\[\s*(?:\d+|SUM)\s*\].+[\d.]+\s+[KMG]?bits/sec.+receiver$')
    key = ''
    ans = {}
    for line in cleaned.splitlines():
        if '====== iperf BASIC_UDP begin ======' in line:
            key = 'iperf BASIC_UDP'
        elif '====== iperf BASIC_TCP begin ======' in line:
            key = 'iperf BASIC_TCP'
        elif '====== iperf PARALLEL_UDP begin ======' in line:
            key = 'iperf PARALLEL_UDP'
        elif '====== iperf PARALLEL_TCP begin ======' in line:
            key = 'iperf PARALLEL_TCP'
        elif '====== iperf REVERSE_UDP begin ======' in line:
            key = 'iperf REVERSE_UDP'
        elif '====== iperf REVERSE_TCP begin ======' in line:
            key = 'iperf REVERSE_TCP'
        if not key:
            continue
        line_s = line.strip()
        if pat.match(line_s):
            parts = line_s.split()
            for i, tok in enumerate(parts):
                if tok in ('Kbits/sec', 'Mbits/sec', 'Gbits/sec') and i > 0:
                    val = float(parts[i - 1])
                    if tok == 'Kbits/sec':
                        val = val / 1000.0
                    elif tok == 'Gbits/sec':
                        val = val * 1024.0
                    ans[key + ' (Mbits/sec)'] = round(val, 3)
                    break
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

        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)

        if arch == 'riscv64':
            bb = '/sdcard/riscv/musl/busybox'
            setup_cmds = [
                f'{bb} --install -s /bin',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64-sf.so.1',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64.so.1',
                f'{bb} mkdir -p /var/tmp /tmp',
                'cd /riscv/musl',
            ]
        else:
            bb = '/sdcard/loongarch/musl/busybox'
            setup_cmds = [
                f'{bb} --install -s /bin',
                f'{bb} mkdir -p /lib64 /usr/lib64 /var/tmp /tmp',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib/ld-musl-loongarch64-lp64d.so.1',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib64/ld-musl-loongarch-lp64d.so.1',
                'cd /loongarch/musl',
            ]

        for sc in setup_cmds:
            proc.stdin.write(f'{sc}\n'.encode())
        proc.stdin.flush()
        wait_for(lambda t: re.search(r'/(?:riscv|loongarch)/musl #\s*$', t) is not None, 15)

        marker = 'NET_SUITE_DONE'
        cmds = []
        if args.suite in ('netperf', 'all'):
            cmds.append('./busybox sh netperf_testcode.sh')
        if args.suite in ('iperf', 'all'):
            cmds.append('./busybox sh iperf_testcode.sh')
        full_cmd = '; '.join(cmds) + f'; printf "\\n%s:0\\n" "{marker}"'

        proc.stdin.write(f'{full_cmd}\n'.encode())
        proc.stdin.flush()

        text = wait_for(lambda t: re.search(rf'(?:^|\n){marker}:(\d+)(?:\n|$)', t) is not None, args.test_timeout)

        metrics = {}
        if args.suite in ('netperf', 'all'):
            metrics.update(parse_netperf(text))
        if args.suite in ('iperf', 'all'):
            metrics.update(parse_iperf(text))
        result['metrics'] = metrics

        if metrics:
            result['status'] = 'PASS'
        else:
            result['failure'] = 'No netperf/iperf metrics found in output'

        # Clean QMP shutdown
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
    result['failure'] = f'{type(e).__name__}: {e}'
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
        result['qemu_exit_code'] = proc.returncode
        result['termination'] = 'terminated'
finally:
    control_dir.cleanup()

(out / 'metrics.json').write_text(json.dumps(result['metrics'], indent=2) + '\n')
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(json.dumps(result, indent=2))
sys.exit(0 if result['status'] == 'PASS' else 1)
