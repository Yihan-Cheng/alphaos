#!/usr/bin/env python3
"""Report official adapter readiness without treating historical tests as regional grades."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import re
root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--check', action='store_true')
parser.add_argument('--config', type=Path, default=root / 'config/regional-evaluation.local.json')
args = parser.parse_args()
config = args.config if args.config.is_file() else root / 'config/regional-evaluation.example.json'
data = json.loads(config.read_text())
missing = []
invalid = []
def visit(value, prefix=''):
    for key, child in value.items():
        name = prefix + key
        if isinstance(child, dict): visit(child, name + '.')
        elif child is None or child is False or child == '': missing.append(name)
        elif name.endswith('sha256') and (not isinstance(child, str) or not re.fullmatch('[0-9a-fA-F]{64}', child)): invalid.append(name)
        elif name == 'cpus' and (not isinstance(child, int) or isinstance(child, bool) or child < 1): invalid.append(name)
        elif name == 'timeout' and (not isinstance(child, (int, float)) or child <= 0): invalid.append(name)
        elif name == 'command' and (not isinstance(child, list) or not child or not all(isinstance(x, str) and x for x in child)): invalid.append(name)
visit(data)
# Presence of fields alone never certifies judge behavior or enables an invented parser.
status = 'NOT_READY' if missing or invalid else 'CONFIG_COMPLETE_REQUIRES_PLATFORM_ADAPTER_VALIDATION'
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-official-readiness')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash。

```bash
cd {root}
make official-check
```

预期当前 NOT_READY / 退出 2；所缺字段在 result.json。正式配置和账号信息尚未提供，不执行评测或生成成绩。
未来复制 config/regional-evaluation.example.json 为 regional-evaluation.local.json，按平台真实配置填写，不写密码/密钥；字段齐全后仍需验证实际 runner 与判分器。
''')
result = {'status': status, 'official_result': 'NOT_RUN', 'missing_fields': missing, 'invalid_fields': invalid, 'config_sha256': hashlib.sha256(config.read_bytes()).hexdigest(), 'executed_runner': False, 'note': 'User confirmed official platform resources and board information will be provided later.'}
(out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')
print(f'{status}: regional evaluation NOT_RUN; {out.relative_to(root)}')
if missing: print('Missing:', ', '.join(missing))
if invalid: print('Invalid:', ', '.join(invalid))
raise SystemExit(2)
