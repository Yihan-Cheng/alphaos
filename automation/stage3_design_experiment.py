#!/usr/bin/env python3
"""S3-04 isolated counterfactual: flush cached pages even when software dirty is false.

Diagnostic prototype only. No core files or kernel artifacts in the active checkout are modified.
"""
from pathlib import Path
import datetime
import difflib
import hashlib
import json
import os
import shutil
import subprocess
import sys

root=Path(__file__).resolve().parents[1]
out=root/'tests/results'/datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-stage3-design')
out.mkdir(parents=True);sandbox=out/'sandbox';sandbox.mkdir()
def sha(path):
 h=hashlib.sha256()
 with path.open('rb') as f:
  while b:=f.read(8*1024*1024):h.update(b)
 return h.hexdigest()
def save(path,data):path.write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n')
protected=['kernel-rv','kernel-la','os/src/fs/ext4/inode.rs','os/src/mm/vm/uvm.rs','hal/src/component/pagetable/riscv64.rs','hal/src/component/pagetable/loongarch64.rs','tests/runtime.lock.json','.cache/runtime/alphaos-smoke.img']
before={name:sha(root/name) for name in protected}
(out/'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；已有固定 Rust/vendor/musl 工具链、构建产物和运行资源。

```bash
cd {root}
python3 automation/stage3_design_experiment.py
```

预期 PASS: S3-04 isolated counterfactual / 0；任一失败则 FAIL / 1。仅诊断，不作性能对比或正式修复。
本目录导出当前非忽略源码到 sandbox；复用只读使用的 vendor、编译器/归档和基盘，生成产物全部在 sandbox。
唯一核心差异为 fsync 不再跳过软件 dirty=false 的缓存页，并记录页偏移/dirty；patch.diff 与 source-export.json 固定输入。
调用 sandbox 的 S3-03 工具 --runs 1（每架构三场景、各两个新 QEMU），不是五次正式基准；内部 make test 构建两个架构。
result.json 保存原型逐项证据、dirty=false 页记录、主工作区前后哈希；不会提交/推送或合入这个补丁。
''')
rows=[];failure=None
try:
 names=subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=root).decode().split('\0')
 names=sorted({n for n in names if n and (root/n).is_file()})
 manifest={}
 for name in names:
  source=root/name;dest=sandbox/name;dest.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(source,dest);manifest[name]=sha(source)
 save(out/'source-export.json',manifest)
 for name in ['.cache/chronix-vendor.tar.xz','vendor','.cache/native/downloads','.cache/native/toolchains','.cache/runtime/alphaos-smoke.img','.cache/runtime/fw_dynamic.bin']:
  source=root/name
  if not source.exists():raise RuntimeError('Missing preverified shared input: '+name)
  dest=sandbox/name;dest.parent.mkdir(parents=True,exist_ok=True);dest.symlink_to(source,target_is_directory=source.is_dir())
 path=sandbox/'os/src/fs/ext4/inode.rs';original=path.read_text();guard='                if !page.is_dirty() { continue; }'
 assert original.count(guard)==1
 modified=original.replace(guard,'                info!("S304_FORCE_FLUSH offset={} dirty={}", offset, page.is_dirty());')
 path.write_text(modified)
 (out/'patch.diff').write_text(''.join(difflib.unified_diff(original.splitlines(True),modified.splitlines(True),fromfile='a/os/src/fs/ext4/inode.rs',tofile='b/os/src/fs/ext4/inode.rs')))
 env={**os.environ,'CARGO_HOME':str(out/'cargo-home'),'ALPHAOS_OFFLINE':'1','ALPHAOS_SMP':'0'}
 with (out/'prototype.log').open('w') as log:
  log.write('$ python3 automation/stage3_benchmark.py --runs 1 (sandbox)\n');log.flush()
  p=subprocess.run([sys.executable,'automation/stage3_benchmark.py','--runs','1'],cwd=sandbox,env=env,stdout=log,stderr=subprocess.STDOUT)
  log.write(f'\nEXIT={p.returncode}\n')
 results=sorted((sandbox/'tests/results').glob('*-stage3-benchmark/result.json'));assert len(results)==1
 inner_path=results[0];inner=json.loads(inner_path.read_text())
 for sample in inner['samples']:
  write=sandbox/sample['write_evidence'];read=sandbox/sample['read_evidence']
  serial=(write.parent/'serial.log').read_text(errors='replace')
  false_lines=[line for line in serial.splitlines() if 'S304_FORCE_FLUSH' in line and 'dirty=false' in line]
  rows.append({'architecture':sample['architecture'],'mode':sample['mode'],'correctness':sample['correctness'],
               'writer':str(write.relative_to(root)),'reader':str(read.relative_to(root)),
               'software_clean_flush_records':len(false_lines),'example_records':false_lines[:3]})
 if p.returncode or inner['status']!='PASS' or len(rows)!=6 or not all(r['correctness']=='PASS' for r in rows):
  raise RuntimeError('Prototype did not pass all six bounded scenarios')
 assert all(r['software_clean_flush_records']>=3 for r in rows if r['mode']=='shared-read-first')
except Exception as exc:failure=f'{type(exc).__name__}: {exc}'
after={name:sha(root/name) for name in protected}
status='PASS' if not failure and before==after else 'FAIL'
result={'status':status,'task':'S3-04','scope':'ONE_ISOLATED_COUNTERFACTUAL_NOT_SELECTED_DESIGN_OR_SMP_CERTIFICATION',
        'actual_date':'2026-10-28','shared_read_only_inputs':'vendor/native toolchain archives+executables/canonical runtime via symlinks; generated outputs local',
        'protected_before':before,'protected_after':after,'active_checkout_unchanged':before==after,
        'samples':rows,'failure':failure,'performance_measured':False,'prototype_only':True,
        'runner_sha256':sha(Path(__file__))}
save(out/'result.json',result)
print(f'{status}: S3-04 isolated counterfactual; {out.relative_to(root)}')
if failure:print(failure)
raise SystemExit(0 if status=='PASS' else 1)
