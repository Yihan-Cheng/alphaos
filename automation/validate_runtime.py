#!/usr/bin/env python3
"""Run bounded ABI/stress, separate-boot persistence, and optional SMP experiments with honest results."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import shutil
import subprocess
import sys

root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--mode', choices=['extended', 'persistence', 'smp', 'all'], default='all')
args = parser.parse_args()
out = root / 'tests/results' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-validation')
out.mkdir(parents=True)
(out / 'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；固定工具链、源码 C 库构建和含 ABI probe 的锁定测试盘已准备。

```bash
cd {root}
make validate-runtime MODE={args.mode}
```

每个实际执行的用例都通过才退出 0，否则退出 1；result.json 分别列出 PASS/FAIL，不能把 PARTIAL 当作全通过。
extended 覆盖有限 syscall 语义及 128 次文件操作/32 次进程创建，不是完整兼容或长时压力。
persistence 只写本目录独立 raw 副本，两个全新 QEMU 进程分别写入+fsync、重启读回，不是掉电恢复保证。
smp 使用显式启用 smp 的内核和 2 核，要求两核进入调度及相同工作流；结束后恢复默认单核构建，不等于任意并发/SMP 正确性。
''')
rows = []; env = os.environ.copy(); env['ALPHAOS_SMP'] = '0'
def sha(path):
    h=hashlib.sha256()
    with path.open('rb') as f:
        while b:=f.read(8*1024*1024):h.update(b)
    return h.hexdigest()

def command(cmd, log, environment=env):
    with (out / log).open('w') as stream:
        stream.write('$ '+' '.join(cmd)+'\n');stream.flush()
        p=subprocess.run(cmd,cwd=root,env=environment,stdout=stream,stderr=subprocess.STDOUT)
        stream.write(f'\nEXIT={p.returncode}\n')
    return p.returncode

def smoke(arch, name, options):
    before=set((root/'tests/results').glob(f'*-smoke-{arch}/result.json'))
    code=command([sys.executable,str(root/'automation/smoke.py'),'--arch',arch,'--step-timeout','45',*options],f'{arch}-{name}.log')
    created=set((root/'tests/results').glob(f'*-smoke-{arch}/result.json'))-before
    result=json.loads(next(iter(created)).read_text()) if len(created)==1 else {'status':'FAIL','failure':'Missing or ambiguous evidence'}
    row={'architecture':arch,'case':name,'exit_code':code,'status':result['status'],'failure':result.get('failure'),'evidence':str(next(iter(created)).relative_to(root)) if len(created)==1 else None}
    rows.append(row);print(arch,name,row['status'],flush=True)
    return result

try:
    if command(['make','test'],'build.log'):
        raise RuntimeError('Default build/test failed')
    if args.mode in ['extended','all']:
        for arch in ['riscv64','loongarch64']:smoke(arch,'extended',['--extended'])
    if args.mode in ['persistence','all']:
        lock=json.loads((root/'tests/runtime.lock.json').read_text());base=root/lock['image']['repository_path']
        for arch in ['riscv64','loongarch64']:
            disk_dir=out/'disks'/arch;disk_dir.mkdir(parents=True)
            for role in ['root','data']:
                disk=disk_dir/(role+'.img')
                subprocess.run(['cp','--sparse=always','--',str(base),str(disk)],check=True);disk.chmod(0o600)
            written=smoke(arch,'persist-write',['--persistence-phase','write','--disk-directory',str(disk_dir)])
            if written['status']!='PASS':continue
            receipt={'writer_result':'PASS','disk_hashes':{role:sha(disk_dir/(role+'.img')) for role in ['root','data']}}
            (disk_dir/'write-result.json').write_text(json.dumps(receipt,indent=2)+'\n')
            smoke(arch,'persist-read',['--persistence-phase','read','--disk-directory',str(disk_dir)])
    if args.mode in ['smp','all']:
        try:
            for arch in ['riscv64','loongarch64']:
                smp_env=env.copy();smp_env['ALPHAOS_SMP']='1'
                code=command(['./automation/build.sh',arch],f'{arch}-smp-build.log',smp_env)
                if code:rows.append({'architecture':arch,'case':'smp-build','status':'FAIL','exit_code':code});continue
                for run in range(1,4):
                    smoke(arch,f'smp2-{run}',['--cpus','2','--extended'])
        finally:
            if command(['make','test'],'restore-default.log'):
                rows.append({'case':'restore-default','status':'FAIL'})
except Exception as exc:
    rows.append({'case':'harness','status':'FAIL','failure':str(exc)})
status='PASS' if rows and all(r['status']=='PASS' for r in rows) else 'PARTIAL'
(out/'result.json').write_text(json.dumps({'status':status,'mode':args.mode,'cases':rows,'scope':'Bounded local QEMU validation; not full syscall, stress, power-loss, SMP or board certification'},indent=2)+'\n')
print(f'{status}: runtime validation {args.mode}; {out.relative_to(root)}')
raise SystemExit(0 if status=='PASS' else 1)
