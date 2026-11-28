#!/usr/bin/env python3
"""Run selected musl LTP executables in independent, snapshot-backed QEMU guests."""
import argparse
import concurrent.futures
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import resource
import selectors
import shlex
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
ARCH_DIR = {'riscv64': 'riscv', 'loongarch64': 'loongarch'}
ANSI = re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')
PANIC = re.compile(rb'\bpanicked at\b|\bkernel panic\b|\bKERNEL_PANIC\b', re.I)
COUNTERS = ('passed', 'failed', 'broken', 'skipped', 'warnings')


def positive(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError('expected a positive integer')
    return number


def ltp_result(output, rc):
    text = output.decode(errors='replace')
    _, header, summary = text.rpartition('Summary:')
    counts = {k: int(v) for k, v in re.findall(r'^(passed|failed|broken|skipped|warnings)\s+(\d+)\s*$', summary, re.M)} if header else {}
    if counts.get('broken') or 'TBROK:' in text:
        status = 'BROKEN'
    elif counts.get('failed') or 'TFAIL:' in text:
        status = 'FAIL'
    elif rc == 32 and 'TCONF:' in text:
        status = 'SKIP'
    elif rc or len(counts) != len(COUNTERS) or counts['warnings'] or not counts['passed']:
        status = 'INCOMPLETE'
    else:
        status = 'PASS_WITH_SKIP' if counts['skipped'] else 'PASS'
    return {'status': status, 'exit_code': rc, 'counts': counts}


def read_until(proc, polling, log, marker, timeout):
    deadline = time.monotonic() + timeout
    data = bytearray()
    while (remaining := deadline - time.monotonic()) > 0:
        if not polling.select(remaining):
            break
        chunk = os.read(proc.stdout.fileno(), 65536)
        if not chunk:
            raise RuntimeError('QEMU serial stream closed')
        log.write(chunk)
        window = ANSI.sub(b'', data[-512:] + chunk).replace(b'\r', b'')
        data.extend(chunk)
        if PANIC.search(window):
            raise RuntimeError('kernel panic')
        if match := marker.search(window):
            return ANSI.sub(b'', data).replace(b'\r', b''), match
    raise TimeoutError('guest deadline exceeded')


def run_shard(out, arch, index, cases, command, args, live, lock):
    dest = out / f'{arch}-{index + 1}'
    dest.mkdir()
    record = {'arch': arch, 'command': command, 'cases': {name: {'status': 'NOT_RUN'} for name in cases}}
    start = time.monotonic()
    proc = None
    current = None
    try:
        with (dest / 'serial.log').open('wb', buffering=0) as log, selectors.DefaultSelector() as polling:
            proc = subprocess.Popen(command, cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    stderr=subprocess.STDOUT, bufsize=0)
            with lock:
                live.add(proc.pid)
            polling.register(proc.stdout, selectors.EVENT_READ)
            read_until(proc, polling, log, re.compile(rb'^/ #\s*\Z', re.M), args.boot_timeout)
            base = f'/{ARCH_DIR[arch]}/musl'
            ltp = f'{base}/ltp'
            setup = (f'{base}/busybox --install -s /bin && cd /tmp && export LTPROOT={ltp} '
                     f'PATH={ltp}/testcases/bin:/bin:$PATH; printf "\\nSHARD_READY:%d\\n" "$?"\n')
            proc.stdin.write(setup.encode())
            _, ready = read_until(proc, polling, log, re.compile(rb'^SHARD_READY:(\d+)$', re.M), args.boot_timeout)
            if ready[1] != b'0':
                raise RuntimeError('guest setup failed')
            for current in cases:
                began = time.monotonic()
                marker = f'LTP_EXIT_{current}'
                proc.stdin.write(f'{ltp}/testcases/bin/{current}; printf "\\n{marker}:%d\\n" "$?"\n'.encode())
                output, match = read_until(proc, polling, log, re.compile(rb'^' + marker.encode() + rb':(\d+)$', re.M), args.case_timeout)
                record['cases'][current] = ltp_result(output, int(match[1]))
                record['cases'][current]['wall_s'] = round(time.monotonic() - began, 3)
                current = None
    except (OSError, RuntimeError, TimeoutError) as error:
        record['error'] = str(error)
        if current:
            record['cases'][current]['status'] = 'TIMEOUT' if isinstance(error, TimeoutError) else 'BROKEN'
    finally:
        if proc:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()
            proc.stdout.close()
            proc.stdin.close()
            with lock:
                live.discard(proc.pid)
    record['wall_s'] = round(time.monotonic() - start, 3)
    (dest / 'result.json').write_text(json.dumps(record, indent=2) + '\n')
    return record


def resident_kib(pids):
    pages = 0
    for pid in pids:
        try:
            pages += int(Path(f'/proc/{pid}/statm').read_text().split()[1])
        except (FileNotFoundError, ProcessLookupError):
            pass
    return pages * os.sysconf('SC_PAGE_SIZE') // 1024


def child_cpu_seconds():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--arch', nargs='+', choices=ARCH_DIR, default=list(ARCH_DIR))
    parser.add_argument('--cases', nargs='+', required=True, help='LTP executable names in musl/ltp/testcases/bin')
    parser.add_argument('--jobs', type=positive, default=1, help='maximum simultaneously running QEMU processes')
    parser.add_argument('--shards-per-arch', type=positive, default=1, help='number of independent groups per architecture')
    parser.add_argument('--cpus-per-vm', type=positive, help='defaults to the runtime lock')
    parser.add_argument('--memory-mib', type=positive, help='per VM, defaults to the runtime lock')
    parser.add_argument('--boot-timeout', type=positive, default=35)
    parser.add_argument('--case-timeout', type=positive, default=45)
    args = parser.parse_args()
    if len(set(args.arch)) != len(args.arch) or len(set(args.cases)) != len(args.cases):
        parser.error('duplicate architecture or case')
    if any(not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.-]*', name) for name in args.cases):
        parser.error('expected executable names without paths')

    started = time.monotonic()
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
    out = ROOT / 'tests/results' / f'{stamp}-ltp-shards'
    out.mkdir(parents=True)
    commands = {}
    kernels = {}
    for arch in args.arch:
        plan = subprocess.check_output([sys.executable, ROOT / 'automation/runtime.py', 'plan', '--arch', arch], text=True)
        cmd = shlex.split(plan.splitlines()[0])
        if '-snapshot' not in cmd:
            parser.error('selected runtime profile needs independent QEMU disk snapshots')
        if args.cpus_per_vm:
            cmd[cmd.index('-smp') + 1] = str(args.cpus_per_vm)
        if args.memory_mib:
            cmd[cmd.index('-m') + 1] = f'{args.memory_mib}M'
        commands[arch] = cmd
        with Path(cmd[cmd.index('-kernel') + 1]).open('rb') as kernel:
            kernels[arch] = hashlib.file_digest(kernel, 'sha256').hexdigest()

    count = min(args.shards_per_arch, len(args.cases))
    live = set()
    lock = threading.Lock()
    records = []
    peak_rss = peak_vms = 0
    begin = time.monotonic()
    cpu_start = child_cpu_seconds()
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        pending = {
            pool.submit(run_shard, out, arch, i, args.cases[i::count], commands[arch], args, live, lock)
            for i in range(count) for arch in args.arch
        }
        while pending:
            with lock:
                pids = list(live)
            peak_vms = max(peak_vms, len(pids))
            peak_rss = max(peak_rss, resident_kib(pids))
            done, pending = concurrent.futures.wait(pending, timeout=0.1, return_when=concurrent.futures.FIRST_COMPLETED)
            records.extend(work.result() for work in done)
    ended = time.monotonic()
    cpu = child_cpu_seconds() - cpu_start
    cases = {f"{r['arch']}/{name}": case for r in records for name, case in r['cases'].items()}
    passed = all(c['status'] in ('PASS', 'PASS_WITH_SKIP') for c in cases.values())
    result = dict(status='PASS' if passed else 'FAIL', args=vars(args), cases=cases, kernel_sha256=kernels,
                  runtime_lock_sha256=hashlib.sha256((ROOT / 'tests/runtime.lock.json').read_bytes()).hexdigest(),
                  execution_s=round(ended-begin, 3), total_s=round(ended-started, 3), cpu_s=round(cpu, 3),
                  mean_host_cores=round(cpu/(ended-begin), 2), peak_qemu_rss_kib=peak_rss, peak_vms=peak_vms)
    (out / 'result.json').write_text(json.dumps(result, indent=2, sort_keys=True) + '\n')
    print(f"{result['status']}: {len(cases)} LTP cases, {result['execution_s']}s execution, {result['total_s']}s total; {out}")
    return 0 if passed else 1


if __name__ == '__main__':
    sys.exit(main())
