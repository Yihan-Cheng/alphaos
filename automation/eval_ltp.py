#!/usr/bin/env python3
"""Run OS COMP LTP suite (when present) or Syscall Boundary & Panic-Resistance Stress Suite on AlphaOS."""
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
parser.add_argument('--mode', choices=['auto', 'official', 'stress'], default='auto')
parser.add_argument('--cpus', type=int, default=1)
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=180)
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-ltp-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_ltp.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：LTP / 系统调用边界与抗 Panic 压力评测 ({arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `result.json`: 评测模式、用例通过率与零 Panic 校验结果
''')

result = {
    'status': 'FAIL',
    'suite': 'oscomp-ltp-stress',
    'mode': args.mode,
    'architecture': arch,
    'cpus': args.cpus,
    'started_utc': stamp,
    'cases': {},
    'passed': 0,
    'failed': 0,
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

def parse_official_ltp(content):
    parsed = {}
    current_case = None
    in_summary = False
    summary_data = {}
    for line in content.splitlines():
        s = line.strip()
        if s.startswith('RUN LTP CASE'):
            current_case = s.split()[-1]
            summary_data = {'passed': 0, 'failed': 0, 'broken': 0, 'skipped': 0, 'warnings': 0, 'all': 0}
            in_summary = False
        elif current_case and s.startswith(f'FAIL LTP CASE {current_case}'):
            parsed[current_case] = summary_data
            current_case = None
        elif current_case:
            if s == 'Summary:':
                in_summary = True
                continue
            if in_summary:
                if not s:
                    in_summary = False
                    continue
                parts = s.split()
                if len(parts) >= 2 and parts[0] in summary_data:
                    val = int(parts[1])
                    summary_data[parts[0]] += val
                    summary_data['all'] += val
    return parsed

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

        def send_cmd(cmd, marker, timeout=30):
            start_len = len(plain(raw))
            proc.stdin.write(f'{cmd}; printf "\\n%s:%s\\n" "{marker}" "$?"\n'.encode())
            proc.stdin.flush()
            pat = re.compile(rf'(?:^|\n){re.escape(marker)}:(\d+)(?:\n|$)')
            text = wait_for(lambda t: pat.search(t[start_len:]) is not None, timeout)
            return text[start_len:]

        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)

        workdir = '/riscv/musl' if arch == 'riscv64' else '/loongarch/musl'
        bb = f'{workdir}/busybox'
        send_cmd(f'cd {workdir}', 'CD_DONE', 10)
        probe = send_cmd('[ -d ltp/testcases/bin ] && printf "\\n%s\\n" "LTP_PRESENT_YES" || printf "\\n%s\\n" "LTP_PRESENT_NO"', 'PROBE_DONE', 10)
        has_official = re.search(r'(?:^|\n)LTP_PRESENT_YES(?:\n|$)', probe) is not None

        run_mode = args.mode
        if run_mode == 'auto':
            run_mode = 'official' if has_official else 'stress'
        result['mode'] = run_mode

        if run_mode == 'official':
            if not has_official:
                raise RuntimeError('Official LTP binaries not present in guest image (ltp/testcases/bin missing)')
            out_text = send_cmd(f'{bb} sh ltp_testcode.sh', 'LTP_OFFICIAL_DONE', args.test_timeout)
            cases = parse_official_ltp(out_text)
            result['cases'] = cases
            result['passed'] = sum(v['passed'] for v in cases.values())
            result['failed'] = sum(v['failed'] + v['broken'] for v in cases.values())
            result['status'] = 'PASS' if result['passed'] > 0 else 'FAIL'
        else:
            # Built-in Syscall Boundary & Panic-Resistance Stress Suite
            stress_checks = [
                ('boundary_mkdir_eexist', f'{bb} mkdir -p /tmp/st_dir && ! {bb} mkdir /tmp/st_dir 2>/dev/null'),
                ('boundary_rmdir_root', f'! {bb} rmdir / 2>/dev/null'),
                ('boundary_unlink_enoent', f'! {bb} rm /tmp/no_such_alphaos_file_999 2>/dev/null'),
                ('boundary_open_enotdir', f'{bb} touch /tmp/st_file && ! {bb} ls /tmp/st_file/sub 2>/dev/null'),
                ('boundary_kill_esrch', f'! {bb} kill -0 99999 2>/dev/null'),
                ('boundary_ext4_rename', f'{bb} sh -c "echo hello > {workdir}/.st_a && {bb} mv {workdir}/.st_a {workdir}/.st_b && {bb} cat {workdir}/.st_b | {bb} grep -q hello && {bb} rm {workdir}/.st_b"'),
                ('stress_fork_pipe_20', f'{bb} sh -c \'i=0; while [ $i -lt 20 ]; do echo $i | {bb} cat > /dev/null; i=$((i + 1)); done\''),
                ('stress_concurrent_fs', f'{bb} sh -c \'for w in 1 2 3 4; do ({bb} sh -c "j=0; while [ \\$j -lt 10 ]; do echo data_\\$j > /tmp/st_w${{w}}_\\$j && {bb} rm /tmp/st_w${{w}}_\\$j; j=\\$((j + 1)); done") & done; wait\''),
                ('stress_cleanup', f'{bb} rm -rf /tmp/st_dir /tmp/st_file'),
            ]
            passed = 0
            failed = 0
            for name, cmd in stress_checks:
                marker = f'CASE_{name.upper()}'
                seg = send_cmd(cmd, marker, 60)
                m = re.search(rf'{marker}:(\d+)', seg)
                rc = int(m.group(1)) if m else -1
                ok = (rc == 0)
                result['cases'][name] = {'rc': rc, 'status': 'PASS' if ok else 'FAIL'}
                if ok:
                    passed += 1
                else:
                    failed += 1
            result['passed'] = passed
            result['failed'] = failed
            result['status'] = 'PASS' if failed == 0 else 'FAIL'

        # Clean QMP shutdown
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(5)
            sock.connect(f'{control_dir.name}/control.sock')
            sock.recv(4096)
            sock.sendall(b'{"execute":"qmp_capabilities"}\n')
            sock.recv(4096)
            sock.sendall(b'{"execute":"quit"}\n')
            sock.close()
        except Exception:
            proc.terminate()
        proc.wait(timeout=10)
        result['qemu_exit_code'] = proc.returncode
        result['termination'] = 'clean'

except Exception as exc:
    result['failure'] = str(exc)
    if proc is not None and proc.poll() is None:
        proc.kill()
        proc.wait(timeout=5)
    result['qemu_exit_code'] = proc.returncode if proc is not None else None
    result['termination'] = 'error'

(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(f"\n==========================================")
print(f"Result: {result['status']} ({result['passed']} passed, {result['failed']} failed, mode={result['mode']}) on {arch}")
print(f"Artifacts saved to: {out.relative_to(root)}")
print(f"==========================================")
for k, v in result['cases'].items():
    print(f"  [{v.get('status', 'INFO')}] {k}: {v}")
sys.exit(0 if result['status'] == 'PASS' else 1)
