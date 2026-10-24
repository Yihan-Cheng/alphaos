#!/usr/bin/env python3
"""Fetch exact reference source archives; never run downloaded judging code."""
from pathlib import Path
import hashlib
import json
import os
import shutil
import tarfile
import tempfile
import urllib.request

root = Path(__file__).resolve().parents[1]
lock = json.loads((root / 'tests/resources.lock.json').read_text())
external = root / 'tests/external'
cache = Path(os.environ.get('ALPHAOS_DOWNLOAD_CACHE', external / 'downloads'))
cache.mkdir(parents=True, exist_ok=True)
upstream = external / 'upstream'
upstream.mkdir(parents=True, exist_ok=True)
for item in lock['resources']:
    name = item['name']
    destination = upstream / name
    marker = destination / '.alphaos-source.json'
    if destination.exists():
        if marker.exists() and json.loads(marker.read_text()) == item:
            print(name, 'already prepared at', item['revision'])
            continue
        raise SystemExit(f'Refusing to overwrite existing unrecognized source: {destination}')
    archive = cache / f"{name}-{item['revision']}.tar.gz"
    if not archive.exists():
        partial = archive.with_suffix('.partial')
        with urllib.request.urlopen(item['archive_url'], timeout=90) as response:
            with partial.open('wb') as output:
                shutil.copyfileobj(response, output)
        partial.replace(archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != item['sha256']:
        raise SystemExit(f'SHA256 mismatch: {archive}; source not extracted')
    with tempfile.TemporaryDirectory(dir=upstream) as temporary:
        with tarfile.open(archive) as source:
            source.extractall(temporary, filter='data')
        entries = list(Path(temporary).iterdir())
        if len(entries) != 1 or not entries[0].is_dir():
            raise SystemExit(f'Unexpected archive layout: {name}')
        entries[0].rename(destination)
    marker.write_text(json.dumps(item, ensure_ascii=False, indent=2) + '\n')
    print(name, 'prepared:', destination)
print('Reference sources only. No image download, container pull or official test executed.')
