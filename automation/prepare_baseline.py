#!/usr/bin/env python3
"""Fetch the fixed upstream vendor archive; no parent checkout or Cargo cache needed."""
from pathlib import Path
import argparse
import hashlib
import json
import shutil
import tarfile
import tempfile
import urllib.request

root = Path(__file__).resolve().parents[1]
lock = json.loads((root / 'docs/baseline/chronix-source-lock.json').read_text())
expected = next(f['sha256'] for f in lock['upstream_files'] if f['path'] == 'vendor.tar.xz')
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--archive', type=Path, help='optional local archive, verified against the same SHA-256')
args = parser.parse_args()
cache = root / '.cache'
cache.mkdir(exist_ok=True)
archive = args.archive or cache / 'chronix-vendor.tar.xz'
if not archive.is_file():
    if args.archive:
        parser.error(f'archive does not exist: {archive}')
    url = f"https://raw.githubusercontent.com/THRAI/chronix/{lock['source']['commit']}/vendor.tar.xz"
    print('Downloading', url, flush=True)
    with tempfile.NamedTemporaryFile(dir=cache, delete=False) as temp:
        partial = Path(temp.name)
        try:
            with urllib.request.urlopen(url, timeout=120) as response:
                shutil.copyfileobj(response, temp)
            temp.close()
            if hashlib.sha256(partial.read_bytes()).hexdigest() != expected:
                raise SystemExit('vendor archive SHA-256 mismatch')
            partial.replace(archive)
        finally:
            partial.unlink(missing_ok=True)
if hashlib.sha256(archive.read_bytes()).hexdigest() != expected:
    raise SystemExit('vendor archive SHA-256 mismatch; refusing to extract')
marker = root / 'vendor/.alphaos-archive-sha256'
if marker.exists() and marker.read_text().strip() == expected:
    print('PASS: vendor already prepared from', expected)
else:
    if (root / 'vendor').exists():
        raise SystemExit('vendor exists without matching preparation marker; move it aside before preparing again')
    with tempfile.TemporaryDirectory(dir=cache, prefix='vendor-') as temp:
        staging = Path(temp) / 'vendor'
        staging.mkdir()
        with tarfile.open(archive) as bundle:
            bundle.extractall(staging, filter='data')
        (staging / '.alphaos-archive-sha256').write_text(expected + '\n')
        staging.rename(root / 'vendor')
    print('PASS: verified and prepared vendor', expected)
print('Uses upstream precompiled lwext4 libraries; C source rebuild is a separate check.')
