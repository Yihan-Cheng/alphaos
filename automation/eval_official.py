#!/usr/bin/env python3
"""Run unmodified release disks and locked official judges inside the contest image."""
import argparse
import datetime
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys
import tarfile

ROOT = Path(__file__).resolve().parents[1]


def sha(path):
    value = hashlib.sha256()
    with path.open('rb') as stream:
        for block in iter(lambda: stream.read(4 * 1024 * 1024), b''):
            value.update(block)
    return value.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--arch', required=True, choices=['riscv64', 'loongarch64'])
    parser.add_argument('--timeout', type=int, default=3600)
    parser.add_argument('--container-digest', required=True)
    parser.add_argument('--auxiliary-disk', action='store_true',
                        help='Attach disk.img (RV64) or disk-la.img (LA64) under -snapshot')
    args = parser.parse_args()
    lock = json.loads((ROOT / 'tests/resources.lock.json').read_text())
    image = lock['official_release_images'][args.arch]
    disk = ROOT / image['local_path']
    if not Path('/.dockerenv').exists():
        raise RuntimeError('Run in the official Docker image, not the host environment')
    if args.container_digest != lock['container_digest'] or not args.container_digest:
        raise RuntimeError('Container digest differs from the recorded official image')
    qemu = 'qemu-system-' + args.arch
    version = subprocess.check_output([qemu, '--version'], text=True).splitlines()[0]
    if '10.0.2' not in version:
        raise RuntimeError('Expected official QEMU 10.0.2: ' + version)
    if sha(disk) != image['uncompressed_sha256']:
        raise RuntimeError('Official test disk checksum mismatch')
    runner = next(r for r in lock['resources'] if r['name'] == 'runner')
    archive = ROOT / 'tests/external/downloads' / ('runner-' + runner['revision'] + '.tar.gz')
    if sha(archive) != runner['sha256']:
        raise RuntimeError('Official judge source archive checksum mismatch')
    judges = ROOT / 'tests/external/upstream/runner/kernel/judge'
    # Check each parser against the original locked archive before executing it.
    with tarfile.open(archive) as bundle:
        originals = {Path(m.name).name: bundle.extractfile(m).read()
                     for m in bundle.getmembers()
                     if m.isfile() and '/kernel/judge/judge_' in m.name and m.name.endswith('.py')}
    for path in judges.glob('judge_*.py'):
        if path.read_bytes() != originals.get(path.name):
            raise RuntimeError('Modified judge: ' + path.name)
    kernel = ROOT / ('kernel-rv' if args.arch == 'riscv64' else 'kernel-la')
    command = [qemu, '-kernel', str(kernel), '-m', '1G', '-nographic', '-smp', '1',
               '-drive', f'file={disk},if=none,format=raw,id=x0', '-no-reboot',
               '-rtc', 'base=utc', '-snapshot']
    if args.arch == 'riscv64':
        command += ['-machine', 'virt', '-bios', 'default', '-device',
                    'virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0',
                    '-device', 'virtio-net-device,netdev=net', '-netdev', 'user,id=net']
    else:
        command += ['-device', 'virtio-blk-pci,drive=x0', '-device',
                    'virtio-net-pci,netdev=net0', '-netdev', 'user,id=net0']
    aux = None
    if args.auxiliary_disk:
        aux = ROOT / ('disk.img' if args.arch == 'riscv64' else 'disk-la.img')
        if not aux.is_file():
            parser.error(f'Missing auxiliary disk {aux}')
        device = ('virtio-blk-device,drive=x1,bus=virtio-mmio-bus.1'
                  if args.arch == 'riscv64' else 'virtio-blk-pci,drive=x1')
        command += ['-drive', f'file={aux},if=none,format=raw,id=x1', '-device', device]
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
    out = ROOT / 'tests/results' / (stamp + '-official-release-' + args.arch)
    out.mkdir(parents=True)
    head = subprocess.run(['git', 'rev-parse', 'HEAD'], cwd=ROOT, capture_output=True, text=True)
    result = {
        'status': 'RUNNING', 'architecture': args.arch, 'command': command,
        'base_head': head.stdout.strip() if head.returncode == 0 else None,
        'container_digest': args.container_digest, 'qemu_version': version,
        'kernel_sha256': sha(kernel), 'disk': image, 'judge_revision': runner['revision'],
        'platform_score': None, 'platform_result': 'NOT_RUN', 'groups': {},
        'aggregate_scope': 'THIS_ARCHITECTURE_ONLY_REFERENCE_FORMULA_NOT_PLATFORM_TOTAL',
        'scope': 'OFFICIAL_RELEASE_DISK_AND_REFERENCE_JUDGES_LOCAL_EXECUTION',
    }
    if aux:
        result['auxiliary_disk_sha256'] = sha(aux)
        result['scope'] = 'OFFICIAL_RELEASE_WITH_OPTIONAL_DATA_VOLUME_AND_REFERENCE_JUDGES_LOCAL_EXECUTION'
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    (out / 'README.md').write_text(
        '# Official release test execution\n\n'
        'Run inside the pinned official container from the repository root:\n\n'
        f'```bash\npython3 automation/eval_official.py --arch {args.arch} '
        f'{"--auxiliary-disk " if aux else ""}--timeout {args.timeout} --container-digest {args.container_digest}\n```\n\n'
        'The release disk is immutable under QEMU -snapshot. serial.log is unedited. '
        'Timeout, missing groups and parser errors are retained; local raw scores are not platform grades.\n')
    timed_out = False
    with (out / 'serial.log').open('wb') as serial:
        process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=serial, stderr=subprocess.STDOUT)
        try:
            process.wait(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            timed_out = True
            process.kill()
            process.wait()
    content = (out / 'serial.log').read_text(errors='replace')
    content = re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', content).replace('\r', '')
    chunks = {}
    current = None
    for line in content.splitlines(keepends=True):
        start = re.search(r'#### OS COMP TEST GROUP START ([a-zA-Z0-9-]+) ####', line)
        if start:
            current = start[1]
            chunks.setdefault(current, {'text': '', 'ended': False})
        elif '#### OS COMP TEST GROUP END' in line:
            if current:
                chunks[current]['ended'] = True
            current = None
        elif current:
            chunks[current]['text'] += line
    # Like the reference runner, feed an empty input to groups not reached.
    for path in sorted(judges.glob('judge_*.py')):
        group = path.stem.removeprefix('judge_')
        chunk = chunks.get(group, {'text': '', 'ended': False})
        parsed = subprocess.run([sys.executable, str(path)], input=chunk['text'],
                                capture_output=True, text=True, timeout=30)
        try:
            if parsed.returncode != 0:
                raise ValueError('official parser exited nonzero')
            values = json.loads(parsed.stdout)
            score = sum(float(item.get('score', 0)) for item in values)
            result['groups'][group] = {'started': group in chunks, 'ended': chunk['ended'],
                                       'raw_score': score, 'items': values}
        except (ValueError, TypeError, AttributeError):
            result['groups'][group] = {'started': group in chunks, 'ended': chunk['ended'],
                                       'raw_score': None, 'parser_error': parsed.stderr or parsed.stdout}
    raw_groups = result['groups']
    valid = all(g['raw_score'] is not None for g in raw_groups.values())
    result['reference_aggregate'] = sum(
        500 * math.log10(1 + 9 * max(0, min(g['raw_score'], 10000)) / 10000)
        if 'ltp' in name.lower() else g['raw_score']
        for name, g in raw_groups.items()) if valid else None
    result['qemu_exit_code'] = process.returncode
    result['timed_out'] = timed_out
    result['kernel_panic'] = bool(re.search(r'Panicked at|kernel panic|unhandled trap', content, re.I))
    result['status'] = 'FAILED' if result['kernel_panic'] or (process.returncode != 0 and not timed_out) else (
        'PARTIAL_TIMEOUT' if timed_out else 'EXECUTED')
    result['official_disk_unchanged'] = sha(disk) == image['uncompressed_sha256']
    if aux:
        result['auxiliary_disk_unchanged'] = sha(aux) == result['auxiliary_disk_sha256']
    if not result['official_disk_unchanged'] or not result.get('auxiliary_disk_unchanged', True):
        result['status'] = 'FAILED'
    (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
    print(out.relative_to(ROOT), result['status'], 'reference aggregate:', result['reference_aggregate'])
    for name, group in result['groups'].items():
        print(name, group['raw_score'], 'started=', group['started'], 'ended=', group['ended'])
    return 1 if result['status'] == 'FAILED' else 0


if __name__ == '__main__':
    sys.exit(main())
