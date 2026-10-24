#!/usr/bin/env python3
from pathlib import Path
import json
root=Path(__file__).resolve().parents[1]
status=json.loads((root/'tests/official/status.json').read_text())
print(json.dumps(status,indent=2,ensure_ascii=False))
print('Regional evaluation is not enabled; no official test was executed. NOT_RUN.')
raise SystemExit(2)
