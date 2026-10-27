#!/usr/bin/env python3
"""Drive the real serial shell; validate output independently of QEMU's exit status."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import re
import selectors
import shlex
import subprocess
import socket
import tempfile
import sys
import time
import uuid

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--arch', choices=['riscv64', 'loongarch64'], default='riscv64')
parser.add_argument('--extended', action='store_true', help='run the additional syscall and bounded stress probe')
parser.add_argument('--cpus', type=int, choices=[1, 2, 4], default=1)
parser.add_argument('--persistence-phase', choices=['write', 'read'])
parser.add_argument('--disk-directory', type=Path)
parser.add_argument('--boot-timeout', type=float, default=30)
parser.add_argument('--step-timeout', type=float, default=15)
args = parser.parse_args()
arch = args.arch
stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out = root / 'tests/results' / f'{stamp}-smoke-{arch}'
out.mkdir(parents=True)
nonce = uuid.uuid4().hex[:10]
prefix = f'ALPHAOS_{nonce}'
filename = f'/home/alphaos-smoke-{nonce}.txt'
bb = '/sdcard/' + ('riscv' if arch == 'riscv64' else 'loongarch') + '/musl/busybox'
reproduce = shlex.join([sys.executable, 'automation/smoke.py', *sys.argv[1:]])
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；前置条件：固定工具链和运行资源已准备，内核已构建；cpus>1 需 ALPHAOS_SMP=1 构建。

```bash
cd {root}
{reproduce}
```

预期：PASS: user-mode smoke {arch}，退出 0。默认启动超时 30 秒、每步 15 秒；panic、提前退出、超时或输出错误均失败。
本目录 serial.log 是完整 QEMU 原始输出，commands.json 是实际发送指令及判定结果，result.json 记录哈希和退出状态。
默认使用 snapshot；持久化模式仅写 --disk-directory 中的隔离副本，read 阶段必须先完成 write；共享基盘始终核验不变。
''')
result = {'status': 'FAIL', 'suite': 'user-shell-smoke-v1', 'architecture': arch,
          'started_utc': stamp, 'guest_file': filename, 'snapshot': not bool(args.persistence_phase), 'cpus': args.cpus, 'extended': args.extended, 'persistence_phase': args.persistence_phase,
          'checks': [], 'failure': None, 'qemu_exit_code': None,
          'termination': None, 'runtime_lock_sha256': hashlib.sha256((root / 'tests/runtime.lock.json').read_bytes()).hexdigest()}
commands = []
raw = bytearray()
ansi = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')
panic = re.compile(r'\bpanicked\b|\bKERNEL_PANIC\b|\bkernel panic\b|\bunhandled (?:trap|exception)\b', re.I)

def plain(data):
    return ansi.sub(b'', data).decode(errors='replace').replace('\r', '')

def sha_file(path):
    digest = hashlib.sha256()
    with path.open('rb') as f:
        while chunk := f.read(8 * 1024 * 1024): digest.update(chunk)
    return digest.hexdigest()

def has_line(text, value):
    return value in text.splitlines()

proc = None
control_dir = tempfile.TemporaryDirectory(prefix='alphaos-qmp-')
try:
    plan = subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'plan', '--arch', arch], capture_output=True, text=True, check=True)
    command = shlex.split(plan.stdout.splitlines()[0])
    assert '-snapshot' in command and '-S' not in command
    command[command.index('-smp') + 1] = str(args.cpus)
    if args.persistence_phase:
        if not args.disk_directory:
            raise RuntimeError('Persistence requires an isolated disk directory')
        disk_dir = args.disk_directory.resolve()
        if not disk_dir.is_relative_to((root / 'tests/results').resolve()):
            raise RuntimeError('Writable persistence copies must be under tests/results')
        lock = json.loads((root / 'tests/runtime.lock.json').read_text())
        base = root / lock['image']['repository_path']
        expected = lock['image']['sha256']
        written = json.loads((disk_dir / 'write-result.json').read_text()) if args.persistence_phase == 'read' else None
        for role in ['root', 'data']:
            disk = disk_dir / (role + '.img')
            if not disk.is_file() or disk.is_symlink() or os.path.samefile(disk, base):
                raise RuntimeError('Persistence disk is missing or aliases the locked base')
            expected_hash = written['disk_hashes'][role] if written else expected
            if sha_file(disk) != expected_hash:
                raise RuntimeError('Persistence working disk hash mismatch')
        command.remove('-snapshot')
        for i, arg in enumerate(command):
            if arg.startswith('file=') and 'id=x' in arg:
                role = 'root' if 'id=x0' in arg else 'data'
                command[i] = 'file=' + str(disk_dir / (role + '.img')) + ',' + arg.split(',', 1)[1]
    command += ['-qmp', f'unix:{control_dir.name}/control.sock,server=on,wait=off']
    result['command'] = command
    kernel = root / ('kernel-rv' if arch == 'riscv64' else 'kernel-la')
    result['kernel_sha256'] = hashlib.sha256(kernel.read_bytes()).hexdigest()
    result['base_head'] = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip() if (root / '.git').exists() else None
    builds = sorted((root / 'tests/results').glob(f'*-build-{arch}/result.json'))
    if builds:
        build = json.loads(builds[-1].read_text())
        if build['artifact_sha256'] != result['kernel_sha256']:
            raise RuntimeError('Kernel differs from latest build record; rebuild before smoke')
        result['build_record'] = str(builds[-1].relative_to(root))
        result['source_sha256'] = build['source_sha256']
        result['build_features'] = build['features']
        if args.cpus > 1 and 'smp' not in build['features']:
            raise RuntimeError('Multicore test requires an SMP-enabled kernel build')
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
                        raw.extend(data); serial.write(data); serial.flush()
            raise TimeoutError('Timed out waiting for serial output')
        wait_for(lambda t: 'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$', t), args.boot_timeout)
        result['checks'].append({'name': 'busybox-prompt', 'passed': True})
        steps = [
            ('echo', f'echo {prefix}_ECHO', [f'{prefix}_ECHO']),
            ('pwd', 'cd /home && pwd', ['/home']),
            ('ls', f'{bb} ls -1 /', ['dev', 'proc', 'sdcard', 'home']),
            ('write-read', f"printf 'alphaos-write-{nonce}\\n' > {filename} && {bb} cat {filename}", [f'alphaos-write-{nonce}']),
            ('append-read', f"printf 'alphaos-append-{nonce}\\n' >> {filename} && {bb} cat {filename}", [f'alphaos-write-{nonce}', f'alphaos-append-{nonce}']),
            ('child-shell', f"{bb} sh -c 'echo {prefix}_CHILD; exit 7'; child_rc=$?; echo CHILD_STATUS:$child_rc; test \"$child_rc\" -eq 7", [f'{prefix}_CHILD', 'CHILD_STATUS:7']),
            ('parent-continues', f'echo {prefix}_PARENT', [f'{prefix}_PARENT']),
            ('delete', f'{bb} rm {filename} && test ! -e {filename}', []),
        ]
        probe = '/sdcard/' + ('riscv' if arch == 'riscv64' else 'loongarch') + '/alphaos-probe'
        if args.extended:
            steps += [(name, f'{probe} {name}', [f'PROBE {name} PASS']) for name in ['clock', 'fd', 'pipe', 'vm', 'stress', 'sync-errors']]
        if args.persistence_phase:
            name = 'persist-' + args.persistence_phase
            steps = [(name, f'{probe} {name}', [f'PROBE {name} PASS'])]
        for index, (name, guest_command, expected) in enumerate(steps):
            marker = f'{prefix}_STEP_{index}'
            sent = guest_command + f"; smoke_rc=$?; printf '\\n%s:%s\\n' '{marker}' \"$smoke_rc\"\n"
            start = len(raw)
            entry = {'name': name, 'command': sent.rstrip(), 'expected_lines': expected, 'expected_status_line': marker + ':0', 'passed': False}
            commands.append(entry)
            proc.stdin.write(sent.encode()); proc.stdin.flush()
            text = wait_for(lambda t: re.search(r'(?:^|\n)' + re.escape(marker) + r':-?[0-9]+\n', t) is not None, args.step_timeout)
            output = plain(raw[start:])
            entry['status_lines'] = [line for line in output.splitlines() if line.startswith(marker + ':')]
            entry['passed'] = has_line(output, marker + ':0') and all(has_line(output, line) for line in expected)
            result['checks'].append({'name': name, 'passed': entry['passed']})
            if not entry['passed']:
                raise RuntimeError(f'Unexpected command output or status: {name}')
        if args.cpus > 1:
            online = {int(h) for h in re.findall(r'hart (\d+) start', plain(raw))}
            result['online_harts'] = sorted(online)
            if not set(range(args.cpus)).issubset(online):
                raise RuntimeError('Secondary harts did not enter the kernel scheduler')
        # Use a separate QMP channel; pipe-backed stdio has no Ctrl+A escape multiplexer.
        with socket.socket(socket.AF_UNIX) as control:
            control.settimeout(5)
            control.connect(f'{control_dir.name}/control.sock')
            protocol = control.makefile('rb')
            json.loads(protocol.readline())  # QMP greeting
            control.sendall(b'{"execute":"qmp_capabilities"}\n')
            while 'return' not in json.loads(protocol.readline()):
                pass
            control.sendall(b'{"execute":"quit"}\n')
        proc.wait(timeout=5)
        if proc.returncode != 0:
            raise RuntimeError(f'Unexpected QEMU exit after QMP quit: {proc.returncode}')
        subprocess.run([sys.executable, str(root / 'automation/runtime.py'), 'check'], stdout=subprocess.PIPE, stderr=subprocess.PIPE, check=True)
        result['base_image_unchanged'] = True
        result['termination'] = 'requested-qmp-quit-after-checks'
        result['status'] = 'PASS'
except Exception as exc:
    result['failure'] = f'{type(exc).__name__}: {exc}'
finally:
    if proc is not None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill(); proc.wait()
            result['termination'] = 'forced-after-failure'
        # Preserve unread bytes, including failure/termination diagnostics.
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
print(f"{result['status']}: user-mode smoke {arch}; {out.relative_to(root)}")
if result['failure']:
    print(result['failure'])
raise SystemExit(0 if result['status'] == 'PASS' else 1)
