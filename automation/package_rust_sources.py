#!/usr/bin/env python3
"""Repack the locked Chronix Rust sources for offline contest builds."""
import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import tarfile

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('upstream', type=Path)
parser.add_argument('output', type=Path)
args = parser.parse_args()
lock = json.loads((root / 'docs/baseline/chronix-source-lock.json').read_text())
expected = next(item['sha256'] for item in lock['upstream_files'] if item['path'] == 'vendor.tar.xz')
if hashlib.sha256(args.upstream.read_bytes()).hexdigest() != expected:
    parser.error('upstream archive differs from source lock')

with tarfile.open(args.upstream, "r|xz") as source, tarfile.open(args.output, 'w:xz') as bundle:
    retained = {}
    checksums = []
    for member in source:
        path = PurePosixPath(member.name)
        if not member.isfile() or len(path.parts) < 2 or path.parts[0] == 'lwext4_rust':
            continue
        if path.name == '.cargo-checksum.json':
            checksums.append((member, json.load(source.extractfile(member))))
            continue
        data = source.extractfile(member).read()
        if b'\0' in data or data.startswith((b'!<arch>', b'\x7fELF', b'MZ')):
            continue
        bundle.addfile(member, io.BytesIO(data))
        retained.setdefault(path.parts[0], set()).add('/'.join(path.parts[1:]))
    for member, manifest in checksums:
        crate = PurePosixPath(member.name).parts[0]
        manifest['files'] = {k:v for k,v in manifest['files'].items() if k in retained[crate]}
        data = json.dumps(manifest, sort_keys=True, separators=(',', ':')).encode()
        member.size = len(data)
        bundle.addfile(member, io.BytesIO(data))
