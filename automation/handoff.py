#!/usr/bin/env python3
"""Capture a versioned context snapshot; does not run or certify tests."""
from pathlib import Path
import datetime
import hashlib
import json
import os
import re
import subprocess

root = Path(__file__).resolve().parents[1]
agent = os.environ.get('COLLABORATOR', 'A')
if not re.fullmatch(r'[A-Za-z0-9_-]{1,32}', agent):
    raise SystemExit('COLLABORATOR must be a short identifier using letters, digits, _ or -')

def command(args):
    result = subprocess.run(args, cwd=root, capture_output=True, text=True)
    return result.stdout.strip() if result.returncode == 0 else None

tests = sorted((root / 'tests/results').glob('*/result.json'))
latest = tests[-1] if tests else None
now = datetime.datetime.now(datetime.timezone.utc)
binary = root / 'kernel-rv'
data = dict(captured_at_utc=now.isoformat(), collaborator=agent,
            head=command(['git', 'rev-parse', '--verify', 'HEAD']),
            branch=command(['git', 'branch', '--show-current']),
            worktree=command(['git', 'status', '--short']),
            kernel_sha256=hashlib.sha256(binary.read_bytes()).hexdigest() if binary.exists() else None,
            latest_test_file=str(latest.relative_to(root)) if latest else None,
            latest_test=json.loads(latest.read_text()) if latest else None,
            warning='Existing result snapshot only; no test executed by this command. Verify source hash and commit before reuse.')
out = root / 'collaboration/handoffs' / (now.strftime('%Y%m%dT%H%M%S.%fZ') + '-' + agent + '.json')
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(data, ensure_ascii=False, indent=2) + '\n')
print(out.relative_to(root))
