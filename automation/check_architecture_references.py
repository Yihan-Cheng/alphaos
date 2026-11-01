#!/usr/bin/env python3
"""Audit pinned R02 research sources and locations; does not certify runtime behavior."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import platform
import subprocess
import urllib.request

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--fetch', action='store_true', help='Fetch missing pinned source files into ignored cache')
args = parser.parse_args()
lock_path = root / 'docs/baseline/stage3-architecture-sources.json'
lock = json.loads(lock_path.read_text())
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-stage3-architecture')
out.mkdir(parents=True)
errors = []
records = []


def digest(data):
    return hashlib.sha256(data).hexdigest()


for project in lock['projects']:
    for item in project['files']:
        label = project['project'] + ':' + item['path']
        try:
            path = (root / item['cache']).resolve()
            if not path.is_relative_to((root / '.cache/stage3-architecture').resolve()):
                raise ValueError('Source snapshot must stay in research cache')
            if not path.exists() and args.fetch:
                # Missing files only; a mismatching existing file remains an audit failure.
                with urllib.request.urlopen(item['raw_url'], timeout=30) as stream:
                    data = stream.read()
                if digest(data) != item['sha256']:
                    raise ValueError('Downloaded source hash mismatch')
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
            data = path.read_bytes()
            if digest(data) != item['sha256']:
                raise ValueError('Source SHA-256 mismatch')
            blob = hashlib.sha1(b'blob ' + str(len(data)).encode() + b'\0' + data).hexdigest()
            if blob != item['git_blob']:
                raise ValueError('Git blob mismatch')
            lines = data.decode().splitlines()
            for anchor in item['anchors']:
                if anchor['needle'] not in lines[anchor['line'] - 1]:
                    raise ValueError('Reviewed source location changed')
            records.append({'source': label, 'sha256': digest(data), 'anchors': len(item['anchors'])})
        except (OSError, ValueError, IndexError) as exc:
            errors.append(f'{label}: {exc}')

for item in lock['alphaos_files']:
    try:
        data = (root / item['path']).read_bytes()
        if digest(data) != item['sha256']:
            raise ValueError('Current AlphaOS source differs from research snapshot')
        records.append({'source': 'AlphaOS:' + item['path'], 'sha256': digest(data)})
    except (OSError, ValueError) as exc:
        errors.append(f"{item['path']}: {exc}")

locations = {(p['project'], f['path']): f for p in lock['projects'] for f in p['files']}
finding_ids = set()
for finding in lock.get('findings', []):
    if finding['id'] in finding_ids:
        errors.append('Duplicate finding ID: ' + finding['id'])
    finding_ids.add(finding['id'])
    for source in finding['sources']:
        item = locations.get((source['project'], source['path']))
        if item is None or not any(
            a['line'] == source['line'] and a['needle'] == source['needle']
            for a in item['anchors']
        ):
            errors.append(f"{finding['id']}: unpinned source location")
        elif source['url'] != item['url'] + '#L' + str(source['line']):
            errors.append(f"{finding['id']}: source URL disagrees with pinned location")

command = 'python3 automation/check_architecture_references.py' + (' --fetch' if args.fetch else '')
(out / 'README.md').write_text(f'''# S3-R02 来源核验 · 执行区域

Linux / WSL Bash，Python 3 与 Git；源码锁、当前 AlphaOS 对照源码和 .cache/stage3-architecture 快照可用。

```bash
cd {root}
{command}
```

预期 PASS / 退出 0；缺文件、哈希/源码位置变化退出 1。新克隆缺研究缓存时可加 --fetch，
从锁定 commit 的 raw URL 下载缺失文件并核验 SHA-256，不覆盖已有不匹配快照。
无需父工作区参考仓库。锁更新须重新审阅来源/位置，不能为通过检查自动放宽哈希。

result.json 为本次版本、环境、文件哈希、位置核验及错误。
这里只核验来源可追溯性，不构建参考内核、不运行 QEMU/模型/受控 B 三门槛，不证明研究推断或实际性能。
''')
result = {
    'task': 'S3-R02', 'status': 'PASS' if not errors else 'FAIL',
    'scope': 'PINNED_SOURCE_TRACEABILITY_ONLY', 'command': command, 'cwd': str(root),
    'head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip(),
    'platform': platform.platform(), 'python': platform.python_version(),
    'lock': str(lock_path.relative_to(root)), 'lock_sha256': digest(lock_path.read_bytes()),
    'projects': len(lock['projects']), 'reference_files': sum(len(p['files']) for p in lock['projects']),
    'finding_source_maps': len(finding_ids),
    'alphaos_files': len(lock['alphaos_files']), 'checked': records, 'errors': errors,
    'runtime_retested': False, 'performance_measured': False, 'core_implementation_changed': False,
    'runner_sha256': digest(Path(__file__).read_bytes()),
}
(out / 'result.json').write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
print(f"{result['status']}: R02 architecture source traceability; {out.relative_to(root)}")
for error in errors:
    print(error)
raise SystemExit(0 if not errors else 1)
