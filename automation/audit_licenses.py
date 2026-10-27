#!/usr/bin/env python3
"""Inventory exact dependency declarations and distinguish identified grants from unresolved ones."""
from pathlib import Path
import datetime
import hashlib
import json
import subprocess
root = Path(__file__).resolve().parents[1]
metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--offline', '--format-version', '1'], cwd=root, stderr=subprocess.DEVNULL, text=True))
packages = []
for p in metadata['packages']:
    packages.append({'name': p['name'], 'version': p['version'], 'source': p['source'], 'license': p['license'], 'license_file': p['license_file'], 'manifest': str(Path(p['manifest_path']).relative_to(root)), 'manifest_sha256': hashlib.sha256(Path(p['manifest_path']).read_bytes()).hexdigest()})
source = root / 'third_party/lwext4_rust'
files = []
for name in ['Cargo.toml', 'LICENSE.GPLv2', 'c/lwext4/LICENSE', 'c/lwext4/src/ext4_extent.c', 'c/lwext4/src/ext4_xattr.c', 'c/ulibc.c']:
    p = source / name
    files.append({'path': str(p.relative_to(root)), 'sha256': hashlib.sha256(p.read_bytes()).hexdigest()})
for name in ['c/lwext4/src/ext4_extent.c', 'c/lwext4/src/ext4_xattr.c']:
    text = (source / name).read_text()
    assert 'either version 2' in text and 'any later version' in text
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-licenses')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；vendor 已准备。

```bash
cd {root}
make license-check
```

预期 NEEDS_REVIEW / 退出 2。result.json 保存精确依赖声明、源文件哈希和未闭合项；不是自动法律兼容性批准。
审计说明见 docs/license-review.md；原始许可证和作者保留，不因扫描结果修改授权范围。
''')
result = {'status': 'NEEDS_REVIEW', 'packages': packages, 'evidence_files': files, 'confirmed': ['Pinned C extents/xattr source headers explicitly permit GPL v2 or any later version', 'Original notices preserved, source archive provenance recorded'], 'open': ['Rust wrapper Cargo manifest declares GPL-2.0 without an explicit later-version grant in inspected wrapper files; cannot assume GPL-2.0-or-later from a generic license appendix', 'c/ulibc.c labels musl-derived material; detailed attribution requires upstream clarification'], 'policy_reference': 'https://www.gnu.org/licenses/license-list.en.html#GPLv2'}
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print('NEEDS_REVIEW: license inventory complete; wrapper grant/attribution unresolved;', out.relative_to(root))
raise SystemExit(2)
