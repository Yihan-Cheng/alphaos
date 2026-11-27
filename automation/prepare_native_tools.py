#!/usr/bin/env python3
"""Prepare pinned x86_64-hosted musl cross compilers inside the project cache."""
from pathlib import Path
import hashlib
import json
import platform
import os
import subprocess
import tarfile
import tempfile

root = Path(__file__).resolve().parents[1]
lock = json.loads((root / 'config/native-toolchains.lock.json').read_text())
if platform.machine() != 'x86_64':
    raise SystemExit('Pinned native toolchain host is x86_64; other hosts need a separately verified lock')
cache = root / '.cache/native'; (cache / 'downloads').mkdir(parents=True, exist_ok=True)
receipts = {}
for arch, item in lock['toolchains'].items():
    # The competition image supplies its own musl cross compilers.
    image_triple = f'{arch}-linux-musl'
    image_cc = Path('/opt') / (image_triple + '-cross') / 'bin' / (image_triple + '-gcc')
    if image_cc.is_file():
        machine = subprocess.check_output([image_cc, '-dumpmachine'], text=True).strip()
        if machine != image_triple:
            raise SystemExit(f'Unexpected compiler target {machine} in {image_cc}')
        version = subprocess.check_output([image_cc, '--version'], text=True).splitlines()[0]
        receipts[arch] = {'compiler': str(image_cc), 'version': version, 'source': 'contest-image',
                          'compiler_sha256': hashlib.sha256(image_cc.read_bytes()).hexdigest()}
        continue
    archive = cache / 'downloads' / (item['triple'] + '.tar.xz')
    if not archive.exists():
        if os.environ.get("ALPHAOS_OFFLINE") == "1":
            raise SystemExit(f"Offline native archive missing: {archive}; run make prepare-native first")
        part = archive.with_suffix('.part')
        subprocess.run(['curl', '--fail', '--location', '--retry', '2', '--connect-timeout', '20', '--max-time', '300', '--output', str(part), item['url']], check=True)
        if hashlib.sha256(part.read_bytes()).hexdigest() != item['sha256']:
            part.unlink(); raise SystemExit('Native toolchain download checksum mismatch')
        part.replace(archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != item['sha256']:
        raise SystemExit('Native toolchain archive checksum mismatch')
    dest = cache / 'toolchains' / arch
    marker = dest / '.archive-sha256'
    if not marker.exists():
        if dest.exists():
            raise SystemExit(f'Unverified toolchain directory exists: {dest}')
        dest.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=dest.parent) as td:
            staging = Path(td) / 'payload'; staging.mkdir()
            with tarfile.open(archive) as bundle:
                bundle.extractall(staging, filter='data')
            (staging / '.archive-sha256').write_text(item['sha256'] + '\n')
            staging.rename(dest)
    if marker.read_text().strip() != item['sha256']:
        raise SystemExit('Installed native toolchain marker mismatch')
    matches = list(dest.rglob(item['triple'] + '-gcc'))
    if len(matches) != 1:
        raise SystemExit(f'Cannot identify cross compiler: {arch}')
    cc = matches[0]
    version = subprocess.check_output([str(cc), '--version'], text=True).splitlines()[0]
    receipts[arch] = {'compiler': str(cc.relative_to(root)), 'compiler_sha256': hashlib.sha256(cc.read_bytes()).hexdigest(), 'version': version, 'archive_sha256': item['sha256']}
    print('PASS: native toolchain', arch, version)
(cache / 'toolchains.json').write_text(json.dumps(receipts, indent=2) + '\n')
