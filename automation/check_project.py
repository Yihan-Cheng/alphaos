#!/usr/bin/env python3
"""Check portable repository structure and links, not competition readiness."""
from pathlib import Path
import json
import re
import sys
import tomllib
from urllib.parse import unquote

root = Path(__file__).resolve().parents[1]
required = ['README.md', 'AGENTS.md', 'Makefile', 'Dockerfile', 'config/project.json',
            'collaboration/README.md', 'collaboration/STATUS.md', 'collaboration/CONTEXT.md',
            'collaboration/PLAN.md', 'collaboration/PROMPTS.md', 'docs/contest.md',
            'docs/sources/manifest.json', 'tests/resources.lock.json', 'tests/official/status.json']
errors = [f'Missing {name}' for name in required if not (root / name).is_file()]
for path in [root / 'config/project.json', root / 'tests/resources.lock.json',
             root / 'tests/official/status.json', root / 'docs/sources/manifest.json']:
    if path.exists():
        try:
            json.loads(path.read_text())
        except (ValueError, OSError) as exc:
            errors.append(f'{path.relative_to(root)}: {exc}')
project = json.loads((root / 'config/project.json').read_text())
package = tomllib.loads((root / 'Cargo.toml').read_text())['package']
if (project['display_name'], project['repository_name'], package['name']) != ('AlphaOS', 'alphaos', 'alphaos'):
    errors.append('Project naming is inconsistent')
documents = [root / 'README.md', root / 'AGENTS.md']
for directory in ['docs', 'collaboration', 'design']:
    documents.extend((root / directory).rglob('*.md'))
for path in documents:
    if not path.exists():
        continue
    for link in re.findall(r'\]\(([^)]+)\)', path.read_text()):
        link = link.split('#')[0]
        if not link or '://' in link or link.startswith('mailto:'):
            continue
        if link.startswith('/'):
            errors.append(f'{path.relative_to(root)}: non-portable absolute link {link}')
        elif not (path.parent / unquote(link)).exists():
            errors.append(f'{path.relative_to(root)}: broken link {link}')
for error in errors:
    print('FAIL:', error)
if errors:
    sys.exit(1)
print('PASS: AlphaOS structure, identity, JSON and local document links')
print('Not a submission approval: registration, platform contract, user mode and LoongArch remain incomplete.')
