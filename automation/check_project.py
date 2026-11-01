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
            'docs/01-progress-and-plan.md', 'docs/02-build-and-test.md',
            'docs/03-architecture-and-research.md', 'docs/04-technical-decisions.md',
            'docs/05-contest-and-submission.md', 'THIRD_PARTY.md',
            'docs/sources/manifest.json', 'tests/resources.lock.json', 'tests/official/status.json']
errors = [f'Missing {name}' for name in required if not (root / name).is_file()]
for path in [root / 'config/project.json', root / 'tests/resources.lock.json',
             root / 'tests/official/status.json', root / 'docs/sources/manifest.json', root / 'tests/runtime.lock.json', root / 'config/native-toolchains.lock.json', root / 'config/regional-evaluation.example.json']:
    if path.exists():
        try:
            json.loads(path.read_text())
        except (ValueError, OSError) as exc:
            errors.append(f'{path.relative_to(root)}: {exc}')
project = json.loads((root / 'config/project.json').read_text())
package = tomllib.loads((root / 'Cargo.toml').read_text())['package']
if (project['display_name'], project['repository_name'], package['name']) != ('AlphaOS', 'alphaos', 'alphaos'):
    errors.append('Project naming is inconsistent')
toolchain = tomllib.loads((root / 'rust-toolchain.toml').read_text())['toolchain']['channel']
if project.get('verified_rustc') != '1.86.0-nightly (6067b3631 2025-01-17)' or project.get('rust_toolchain') != toolchain or set(project['implemented_architectures']) != {'riscv64', 'loongarch64'} or project['planned_architectures']:
    errors.append('Project architecture/toolchain metadata differs from the adopted dual-architecture baseline')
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
# Every active Cargo path dependency must stay inside this standalone repository.
for manifest in [root / 'Cargo.toml', *[p for folder in ['os', 'hal', 'utils', 'user', 'third_party'] for p in (root / folder).rglob('Cargo.toml')]]:
    data = tomllib.loads(manifest.read_text())
    def check_paths(value):
        if isinstance(value, dict):
            if 'path' in value and isinstance(value['path'], str):
                target = (manifest.parent / value['path']).resolve()
                if not target.is_relative_to(root.resolve()) or not target.exists():
                    errors.append(f'{manifest.relative_to(root)}: invalid/external Cargo path {value["path"]}')
            for entry in value.values():
                check_paths(entry)
        elif isinstance(value, list):
            for entry in value:
                check_paths(entry)
    check_paths(data)
for error in errors:
    print('FAIL:', error)
if errors:
    sys.exit(1)
print('PASS: AlphaOS structure, identity, JSON and local document links')
print('Not a submission approval: registration and the regional evaluation contract remain unconfirmed.')
