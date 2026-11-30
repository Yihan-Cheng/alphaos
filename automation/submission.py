#!/usr/bin/env python3
"""Inspect or fast-forward the contest remote; never submit a web form."""
import argparse
import datetime
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def git(*args):
    result = subprocess.run(
        ['git', *args], cwd=ROOT, text=True, capture_output=True,
        env={**os.environ, 'GIT_TERMINAL_PROMPT': '0'}, timeout=120,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f'git {args[0]} failed')
    return result.stdout.strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['check', 'dry-run', 'push'])
    parser.add_argument('--branch', help='Verified contest branch; required for publication')
    parser.add_argument('--allow-new-branch', action='store_true',
                        help='Explicitly allow creating the named contest branch')
    args = parser.parse_args()
    project = json.loads((ROOT / 'config/project.json').read_text())
    expected = project['submission_remote'].removesuffix('.git').rstrip('/')
    for direction in ([], ['--push']):
        urls = git('remote', 'get-url', '--all', *direction, 'contest').splitlines()
        if len(urls) != 1 or urls[0].removesuffix('.git').rstrip('/') != expected:
            raise RuntimeError('contest URL differs from config/project.json; inspect remote configuration')
    refs = git('ls-remote', '--symref', 'contest', 'HEAD', 'refs/heads/*')
    print(refs or 'Contest repository has no advertised HEAD or branches.')
    if args.action == 'check':
        print('READ_ACCESS_OK; write permission and platform evaluation are not verified.')
        return
    if not args.branch:
        raise RuntimeError('--branch is required; inspect the platform target before publishing')
    git('check-ref-format', 'refs/heads/' + args.branch)
    if git('status', '--porcelain', '--untracked-files=normal'):
        raise RuntimeError('Working tree is dirty; review and commit the intended candidate first')
    source = git('rev-parse', 'HEAD')
    tree = git('rev-parse', 'HEAD^{tree}')
    target = 'refs/heads/' + args.branch
    previous = next((line.split()[0] for line in refs.splitlines()
                     if line.split()[-1] == target), None)
    if previous:
        git('fetch', '--no-tags', 'contest', target)
        previous = git('rev-parse', 'FETCH_HEAD')
        git('merge-base', '--is-ancestor', previous, source)
    elif not args.allow_new_branch:
        raise RuntimeError('Target branch does not exist; inspect it before using --allow-new-branch')
    refspec = source + ':' + target
    # No force, mirror, tags or automatic merge: server also checks fast-forward.
    git('push', '--dry-run', 'contest', refspec)
    print(f'DRY_RUN_OK: {source} -> contest/{args.branch}')
    if args.action == 'dry-run':
        return
    now = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
    output = ROOT / 'tests/results' / (now + '-contest-sync')
    output.mkdir(parents=True)
    receipt = {
        'status': 'PREPARED', 'source_commit': source, 'source_tree': tree,
        'destination': project['submission_remote'], 'branch': args.branch,
        'previous_commit': previous, 'observed_remote_commit': None,
        'evaluation_status': 'NOT_TRIGGERED_BY_THIS_TOOL',
        'platform_job_id': None, 'platform_score': None,
        'tests_run_by_this_tool': False,
    }
    path = output / 'result.json'
    path.write_text(json.dumps(receipt, indent=2) + '\n')
    try:
        git('push', 'contest', refspec)
        receipt['status'] = 'PUSH_SUCCEEDED_VERIFICATION_PENDING'
        observed = git('ls-remote', 'contest', target).split()
        receipt['observed_remote_commit'] = observed[0] if observed else None
        if receipt['observed_remote_commit'] != source:
            raise RuntimeError('Remote no longer matches candidate; inspect before submitting')
        receipt['status'] = 'SYNCED'
    except Exception:
        if receipt['status'] == 'PREPARED':
            receipt['status'] = 'PUSH_FAILED_OR_RESULT_UNKNOWN'
        raise
    finally:
        path.write_text(json.dumps(receipt, indent=2) + '\n')
        print('Receipt:', path.relative_to(ROOT))
    print('SYNCED; obtain the platform job/report separately. No score is implied.')


if __name__ == '__main__':
    try:
        main()
    except (RuntimeError, subprocess.TimeoutExpired) as exc:
        print(f'ERROR: {exc}', file=sys.stderr)
        sys.exit(1)
