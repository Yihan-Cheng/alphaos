#!/usr/bin/env python3
"""One-way review snapshot. Refuse overwrite of independently changed review files."""
from pathlib import Path
import hashlib,json,shutil,subprocess,sys
root=Path(__file__).resolve().parents[1]
if (root/'.git').exists(): raise SystemExit('This is the submission repository. Work here directly; sync runs only from its parent development project.')
dest=root/'alphaos'
allow=['src','tests/unit','tests/integration','tests/smoke','tests/stress','tests/official/adapter','tests/official/status.json','tests/fixtures','tests/resources.lock.json','design','automation','docs','collaboration','config','AGENTS.md','README.md','.cargo','Cargo.toml','build.rs','Cargo.lock','rust-toolchain.toml','Makefile','.gitignore','.dockerignore','Dockerfile']
state=root/'notes/alphaos-sync-state.json'
old=json.loads(state.read_text()) if state.exists() else {}
hashfile=lambda p:hashlib.sha256(p.read_bytes()).hexdigest()
new={}
for entry in allow:
    p=root/entry
    for f in ([p] if p.is_file() else sorted(p.rglob('*')) if p.exists() else []):
        if f.is_symlink(): raise SystemExit('Refusing symlink: '+str(f))
        if f.is_file() and '__pycache__' not in f.parts:
            new[str(f.relative_to(root))]=hashfile(f)
conflicts=[]
for name in set(old)|set(new):
    p=dest/name
    if p.exists() and (name not in old or hashfile(p)!=old[name]):
        conflicts.append(name)
    elif name in old and not p.exists():
        conflicts.append(name+' (deleted in review)')
if conflicts: raise SystemExit('Review copy has independent changes; preserved: '+', '.join(sorted(conflicts)))
for name in sorted(set(old)|set(new)):
    if name not in new:
        print('DELETE',name)
    elif old.get(name)!=new[name]:
        print('COPY',name)
if '--apply' not in sys.argv:
    print('Preview only. Apply with: python3 automation/sync_submission.py --apply')
    raise SystemExit(0)
dest.mkdir(exist_ok=True)
for name in old.keys()-new.keys():
    p=dest/name
    if p.resolve().is_relative_to(dest.resolve()): p.unlink()
    else: raise SystemExit('Invalid destination')
for name in new:
    p=dest/name
    if not p.resolve().is_relative_to(dest.resolve()): raise SystemExit('Invalid destination')
    p.parent.mkdir(parents=True,exist_ok=True)
    shutil.copy2(root/name,p)
if not (dest/'.git').exists(): subprocess.run(['git','init','-b','main',str(dest)],check=True)
state.write_text(json.dumps(new,indent=2)+'\n')
print('Review snapshot ready. No commit or push performed.')
