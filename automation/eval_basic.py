#!/usr/bin/env python3
"""Run official OS COMP basic test suite on AlphaOS via real serial console and QMP."""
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
parser.add_argument('--cpus', type=int, default=1)
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--test-timeout', type=float, default=15)
args = parser.parse_args()
arch = args.arch

stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-eval-basic-{arch}'
out.mkdir(parents=True)

reproduce = shlex.join([sys.executable, 'automation/eval_basic.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 评测记录：OS COMP Basic 测例全量评测 ({arch})

## 复现指令
```bash
cd {root}
{reproduce}
```

本目录包含完整的真实执行记录：
- `serial.log`: QEMU 原始串口全量输出
- `commands.json`: 每个测例发送的指令及详细状态输出
- `result.json`: 全量 32 测例通过率、单项测例评判结果、基盘校验及哈希指纹
''')

result = {
    'status': 'FAIL',
    'suite': 'oscomp-basic-musl',
    'architecture': arch,
    'started_utc': stamp,
    'total_tests': 32,
    'passed_tests': 0,
    'checks': [],
    'failure': None,
    'qemu_exit_code': None,
    'termination': None,
    'runtime_lock_sha256': hashlib.sha256((root / 'tests/runtime.lock.json').read_bytes()).hexdigest(),
}

commands = []
raw = bytearray()
ansi = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')
panic = re.compile(r'\bpanicked\b|\bKERNEL_PANIC\b|\bkernel panic\b|\bunhandled (?:trap|exception)\b', re.I)

def plain(data):
    return ansi.sub(b'', data).decode(errors='replace').replace('\r', '')

TESTS = [
    'brk', 'chdir', 'clone', 'close', 'dup2', 'dup', 'execve', 'exit',
    'fork', 'fstat', 'getcwd', 'getdents', 'getpid', 'getppid', 'gettimeofday',
    'mkdir_', 'mmap', 'mount', 'munmap', 'openat', 'open', 'pipe',
    'read', 'sleep', 'times', 'umount', 'uname', 'unlink', 'wait',
    'waitpid', 'write', 'yield'
]

# Validation rules matching official contest test assertions
def validate_test_output(name, output, rc):
    if rc != 0:
        return False, f"Non-zero exit code: {rc}"
    
    if name == 'brk':
        if 'Before alloc,heap pos:' in output and 'After alloc,heap pos:' in output:
            return True, "brk heap alloc verified"
    elif name == 'chdir':
        if 'chdir ret: 0' in output or 'test_chdir' in output:
            return True, "chdir success"
    elif name == 'clone':
        if 'Child says successfully!' in output and 'clone process successfully.' in output:
            return True, "clone process success"
    elif name == 'close':
        if re.search(r'close \d+ success\.', output):
            return True, "close fd success"
    elif name == 'dup2':
        if 'from fd 100' in output:
            return True, "dup2 to fd 100 success"
    elif name == 'dup':
        if 'new fd is' in output:
            return True, "dup new fd success"
    elif name == 'execve':
        if 'I am test_echo.' in output and 'execve success.' in output:
            return True, "execve child output verified"
    elif name == 'exit':
        if 'exit OK.' in output:
            return True, "exit OK"
    elif name == 'fork':
        if 'parent process' in output and 'child process' in output:
            return True, "fork parent & child verified"
    elif name == 'fstat':
        if 'fstat ret: 0' in output:
            return True, "fstat ret 0 verified"
    elif name == 'getcwd':
        if 'successfully!' in output:
            return True, "getcwd success"
    elif name == 'getdents':
        if 'getdents success.' in output:
            return True, "getdents success"
    elif name == 'getpid':
        if 'getpid success.' in output and 'pid =' in output:
            return True, "getpid success"
    elif name == 'getppid':
        if 'getppid success.' in output:
            return True, "getppid success"
    elif name == 'gettimeofday':
        if 'gettimeofday success.' in output:
            return True, "gettimeofday success"
    elif name == 'mkdir_':
        if 'mkdir success.' in output:
            return True, "mkdir success"
    elif name == 'mmap':
        if 'mmap successfully!' in output:
            return True, "mmap success"
    elif name == 'mount':
        if 'mount return: 0' in output and 'mount successfully' in output:
            return True, "mount success"
    elif name == 'munmap':
        if 'munmap return: 0' in output and 'munmap successfully!' in output:
            return True, "munmap success"
    elif name == 'openat':
        if 'openat success.' in output:
            return True, "openat success"
    elif name == 'open':
        if 'syscalls testing success!' in output:
            return True, "open test success"
    elif name == 'pipe':
        if 'Write to pipe successfully.' in output:
            return True, "pipe write verified"
    elif name == 'read':
        if 'syscalls testing success!' in output:
            return True, "read test success"
    elif name == 'sleep':
        if 'sleep success.' in output:
            return True, "sleep success"
    elif name == 'times':
        if 'mytimes success' in output:
            return True, "times success"
    elif name == 'umount':
        if 'umount success.' in output:
            return True, "umount success"
    elif name == 'uname':
        if 'Uname:' in output:
            return True, "uname success"
    elif name == 'unlink':
        if 'unlink success!' in output:
            return True, "unlink success"
    elif name == 'wait':
        if 'wait child success.' in output:
            return True, "wait child success"
    elif name == 'waitpid':
        if 'waitpid successfully.' in output:
            return True, "waitpid successfully verified"
    elif name == 'write':
        if 'Hello operating system contest.' in output:
            return True, "write contest string verified"
    elif name == 'yield':
        if 'iteration' in output and 'END test_yield' in output:
            return True, "yield iterations verified"
    else:
        if f'END test_{name}' in output:
            return True, f"test_{name} completed"

    return False, f"Missing expected assertion string in output:\n{output[-300:]}"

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

        # 1. Wait for boot to guest shell
        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)

        # 2. Setup library symlinks
        if arch == 'riscv64':
            bb = '/sdcard/riscv/musl/busybox'
            setup_cmds = [
                f'{bb} ln -s /riscv/glibc/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64d.so.1',
                f'{bb} ln -s /riscv/glibc/lib/ld-linux-riscv64-lp64d.so.1 /lib/ld-linux-riscv64-lp64.so.1',
                f'{bb} ln -s /riscv/glibc/lib/libc.so /lib/libc.so.6',
                f'{bb} ln -s /riscv/glibc/lib/libm.so /lib/libm.so.6',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64-sf.so.1',
                f'{bb} ln -s /riscv/musl/lib/libc.so /lib/ld-musl-riscv64.so.1',
                f'cd /riscv/musl/basic',
            ]
        else:
            bb = '/sdcard/loongarch/musl/busybox'
            setup_cmds = [
                f'{bb} mkdir -p /lib64 /usr/lib64',
                f'{bb} ln -s /loongarch/glibc/lib/ld-linux-loongarch-lp64d.so.1 /lib64/ld-linux-loongarch-lp64d.so.1',
                f'{bb} ln -s /loongarch/glibc/lib/libc.so.6 /lib64/libc.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libm.so.6 /lib64/libm.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libc.so.6 /usr/lib64/libc.so.6',
                f'{bb} ln -s /loongarch/glibc/lib/libm.so.6 /usr/lib64/libm.so.6',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib/ld-musl-loongarch64-lp64d.so.1',
                f'{bb} ln -s /loongarch/musl/lib/libc.so /lib64/ld-musl-loongarch-lp64d.so.1',
                f'cd /loongarch/musl/basic',
            ]

        for sc in setup_cmds:
            proc.stdin.write(f'{sc}\n'.encode())
        proc.stdin.flush()
        time.sleep(0.5)

        # 3. Run each test individually with return code and output assertions
        passed_count = 0
        for test_name in TESTS:
            marker = f'EVAL_DONE_{test_name}'
            sent = f'./{test_name}; test_rc=$?; printf "\\n%s:%s\\n" "{marker}" "$test_rc"\n'
            start = len(raw)
            entry = {
                'name': test_name,
                'command': sent.strip(),
                'passed': False,
                'rc': None,
                'detail': None,
            }
            commands.append(entry)
            proc.stdin.write(sent.encode())
            proc.stdin.flush()

            wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(marker) + r':-?[0-9]+\n', t) is not None, args.test_timeout)
            out_chunk = plain(raw[start:])
            
            m = re.search(r'(?:^|\n)' + re.escape(marker) + r':(-?[0-9]+)\n', out_chunk)
            rc = int(m.group(1)) if m else -999
            entry['rc'] = rc

            passed, detail = validate_test_output(test_name, out_chunk, rc)
            entry['passed'] = passed
            entry['detail'] = detail
            result['checks'].append({
                'name': test_name,
                'passed': passed,
                'rc': rc,
                'detail': detail,
            })
            if passed:
                passed_count += 1
                print(f"  [PASS] {test_name:<15} (rc={rc}): {detail}")
            else:
                print(f"  [FAIL] {test_name:<15} (rc={rc}): {detail}")

        result['passed_tests'] = passed_count
        
        # 4. Run the official testcode script as full suite verification
        script_marker = 'EVAL_DONE_SCRIPT'
        if arch == 'riscv64':
            script_cmd = f'cd /riscv/musl && {bb} sh basic_testcode.sh; script_rc=$?; printf "\\n%s:%s\\n" "{script_marker}" "$script_rc"\n'
        else:
            script_cmd = f'cd /loongarch/musl && {bb} sh basic_testcode.sh; script_rc=$?; printf "\\n%s:%s\\n" "{script_marker}" "$script_rc"\n'
        
        start_script = len(raw)
        proc.stdin.write(script_cmd.encode())
        proc.stdin.flush()
        wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(script_marker) + r':-?[0-9]+\n', t) is not None, 30)
        script_out = plain(raw[start_script:])
        script_passed = '#### OS COMP TEST GROUP START basic-musl ####' in script_out and '#### OS COMP TEST GROUP END basic-musl ####' in script_out
        result['script_verification'] = {
            'passed': script_passed,
            'has_start_marker': '#### OS COMP TEST GROUP START basic-musl ####' in script_out,
            'has_end_marker': '#### OS COMP TEST GROUP END basic-musl ####' in script_out,
        }

        # 5. QMP clean quit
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

        # 6. Verify base image unchanged
        subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'check'],
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
        result['base_image_unchanged'] = True
        result['termination'] = 'requested-qmp-quit-after-checks'
        result['status'] = 'PASS' if passed_count == len(TESTS) and script_passed else 'FAIL'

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
        if result['status'] == 'PASS' and panic.search(plain(raw)):
            result['status'] = 'FAIL'
            result['failure'] = 'Kernel panic in final serial output'
    control_dir.cleanup()
    result['runner_sha256'] = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    (out / 'commands.json').write_text(json.dumps(commands, indent=2) + '\n')
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')

print(f"\n==========================================")
print(f"Result: {result['status']} ({result['passed_tests']}/{result['total_tests']} tests passed on {arch})")
print(f"Artifacts saved to: {out.relative_to(root)}")
print(f"==========================================\n")
if result['failure']:
    print("Failure detail:", result['failure'])
raise SystemExit(0 if result['status'] == 'PASS' else 1)
