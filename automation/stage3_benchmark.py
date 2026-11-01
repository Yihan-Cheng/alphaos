#!/usr/bin/env python3
"""Isolated single-core S3-03 file consistency experiments; never changes locked disks or kernels."""
from pathlib import Path
import argparse
import datetime
import hashlib
import json
import os
import re
import selectors
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import uuid

root=Path(__file__).resolve().parents[1]
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--runs',type=int,default=5)
parser.add_argument('--arch',choices=['all','riscv64','loongarch64'],default='all')
args=parser.parse_args()
if not 1<=args.runs<=10:parser.error('--runs must be 1..10; fewer than 5 is diagnostic only')
out=root/'tests/results'/datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-stage3-benchmark')
out.mkdir(parents=True)
lock=json.loads((root/'tests/runtime.lock.json').read_text())
base=root/lock['image']['repository_path']
arches=['riscv64','loongarch64'] if args.arch=='all' else [args.arch]
modes=['buffered','shared-write-first','shared-read-first']
def sha(path):
 h=hashlib.sha256()
 with path.open('rb') as stream:
  while chunk:=stream.read(8*1024*1024):h.update(chunk)
 return h.hexdigest()
def save(path,data):path.write_text(json.dumps(data,ensure_ascii=False,indent=2)+'\n')
def command(cmd,name):
 with (out/name).open('w') as stream:
  stream.write('$ '+' '.join(str(x) for x in cmd)+'\n');stream.flush()
  p=subprocess.run(cmd,cwd=root,stdout=stream,stderr=subprocess.STDOUT,env={**os.environ,'ALPHAOS_SMP':'0'})
  stream.write(f'\nEXIT={p.returncode}\n')
 if p.returncode:raise RuntimeError(f'{name} failed: {p.returncode}')
(out/'README.md').write_text(f'''# 执行区域

Linux / WSL Bash；固定 Rust/vendor/musl 工具链、QEMU、debugfs 和锁定基盘已准备。

```bash
cd {root}
python3 automation/stage3_benchmark.py --runs {args.runs} --arch {args.arch}
```

完整样本各配置至少 5 次独立重复。每次 writer/reader 是两台全新 QEMU；单核 1GiB，16 次写+fsync，定时不含启动/制盘/预热。
全部正确预期 PASS / 0；正确性或执行失败报告 PARTIAL / 1，保留原始失败，不以低耗时计作优化。
基盘与 tests/runtime.lock.json 不变；只在本目录的 raw 副本写入自建 probe/种子并执行测试。
result.json/measurements.csv 记录全部样本；每次目录 serial.log、result.json 保存真实指令、退出码和内容校验。
少于 5 次为诊断，不能作正式基准。主机缓存不清空；guest 预热文件缓存，主机/内核日志噪声均包含在测量中。
''')
ansi=re.compile(rb'\x1b\[[0-?]*[ -/]*[@-~]')
panic=re.compile(r'\bpanicked\b|kernel panic|unhandled (?:trap|exception)',re.I)
def plain(raw):return ansi.sub(b'',raw).decode(errors='replace').replace('\r','')
def vm(arch,mode,phase,disks,folder,kernel_hash):
 folder.mkdir();profile=lock['architectures'][arch]
 exe=shutil.which(os.environ.get('KERNEL_QEMU_RV' if arch=='riscv64' else 'KERNEL_QEMU_LA',profile['qemu_command']))
 assert exe and sha(Path(exe))==profile['qemu_sha256']
 values={'root':str(root),'main_disk':str(disks['root']),'data_disk':str(disks['data'])}
 cmd=[exe,*[a.format(**values) for a in profile['arguments']]];cmd.remove('-snapshot')
 assert cmd[cmd.index('-smp')+1]=='1'
 for disk in disks.values():assert disk.is_relative_to(out) and not disk.is_symlink() and not os.path.samefile(disk,base)
 program='/sdcard/'+('riscv' if arch=='riscv64' else 'loongarch')+'/s3-file-bench'
 marker='S3_EXIT_'+uuid.uuid4().hex[:12]
 sent=f"{program} {mode} {phase}; s3_rc=$?; printf '\\n%s:%s\\n' '{marker}' \"$s3_rc\"\n"
 raw=bytearray();proc=None
 result={'status':'FAIL','architecture':arch,'mode':mode,'phase':phase,'command':cmd,'guest_command':sent.rstrip(),'cpus':1,'kernel_sha256':kernel_hash,'failure':None,'guest_exit':None,'qemu_exit':None}
 with tempfile.TemporaryDirectory(prefix='alphaos-s3-qmp-') as tmp:
  control=Path(tmp)/'control.sock';cmd+=['-qmp',f'unix:{control},server=on,wait=off']
  with (folder/'serial.log').open('wb') as serial:
   try:
    proc=subprocess.Popen(cmd,cwd=root,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,bufsize=0)
    selector=selectors.DefaultSelector();selector.register(proc.stdout,selectors.EVENT_READ)
    def wait(predicate,seconds=45):
     deadline=time.monotonic()+seconds
     while time.monotonic()<deadline:
      text=plain(raw)
      if panic.search(text):raise RuntimeError('Kernel panic/unhandled trap')
      if predicate(text):return text
      if proc.poll() is not None:raise RuntimeError('QEMU exited before guest result')
      for key,_ in selector.select(0.2):
       data=os.read(key.fileobj.fileno(),65536)
       if data:raw.extend(data);serial.write(data);serial.flush()
     raise TimeoutError('Guest serial timeout')
    wait(lambda t:'into user mode initproc' in t and re.search(r'(?:^|\n)/ #\s*$',t))
    start=len(raw);proc.stdin.write(sent.encode());proc.stdin.flush()
    wait(lambda t:re.search(r'(?:^|\n)'+re.escape(marker)+r':-?\d+\n',t))
    text=plain(raw[start:]);result['guest_exit']=int(re.search(r'(?:^|\n)'+re.escape(marker)+r':(-?\d+)\n',text).group(1))
    expected=(rf'^S3_BENCH mode={mode} ns=(\d+) iterations=16 bytes=(\d+) contract=PASS$' if phase=='write' else rf'^S3_READ mode={mode} bytes=8197 contract=PASS$')
    matched=re.search(expected,text,re.M)
    if matched and result['guest_exit']==0:
     result['status']='PASS'
     if phase=='write':result.update(batch_ns=int(matched.group(1)),iterations=16,bytes_per_iteration=int(matched.group(2)))
    else:result['failure']='Guest contract failed: '+str(re.findall(r'^S3_(?:ERROR|MISMATCH).*$',text,re.M))
    with socket.socket(socket.AF_UNIX) as channel:
     channel.settimeout(5);channel.connect(str(control));protocol=channel.makefile('rb');json.loads(protocol.readline())
     channel.sendall(b'{"execute":"qmp_capabilities"}\n')
     while 'return' not in json.loads(protocol.readline()):pass
     channel.sendall(b'{"execute":"quit"}\n')
    proc.wait(timeout=5)
    if proc.returncode!=0:raise RuntimeError('Abnormal QEMU exit')
    result['termination']='qmp-quit-after-guest-result'
   except Exception as exc:
    result['status']='FAIL';result['failure']=f'{type(exc).__name__}: {exc}'
   finally:
    if proc is not None:
     if proc.poll() is None:
      proc.terminate()
      try:proc.wait(timeout=3)
      except subprocess.TimeoutExpired:proc.kill();proc.wait()
      result['termination']='forced-after-runner-failure'
     remainder=proc.stdout.read()
     if remainder:raw.extend(remainder);serial.write(remainder)
     result['qemu_exit']=proc.returncode
     if panic.search(plain(raw)):result['status']='FAIL';result['failure']='Kernel panic/unhandled trap'
    save(folder/'result.json',result)
 return result
samples=[];failure=None;template=out/'research-template.img';configuration={}
try:
 assert sha(base)==lock['image']['sha256']
 command([sys.executable,'automation/runtime.py','check'],'runtime-check.log')
 command(['make','test'],'build.log')
 tools=json.loads((root/'.cache/native/toolchains.json').read_text());binaries={};builds={}
 for arch in arches:
  build_path=sorted((root/'tests/results').glob(f'*-build-{arch}/result.json'))[-1]
  builds[arch]=json.loads(build_path.read_text());assert builds[arch]['features']==['net']
  assert sha(root/builds[arch]['artifact'])==builds[arch]['artifact_sha256']
  compiler=root/tools[arch]['compiler'];assert sha(compiler)==tools[arch]['compiler_sha256']
  binary=out/('probe-'+arch);binaries[arch]=binary
  flags=['-march=rv64gc','-mabi=lp64d'] if arch=='riscv64' else ['-mabi=lp64d','-mno-lsx','-mno-lasx']
  command([str(compiler),'-static','-O2','-g0','-fno-pie','-no-pie',*flags,str(root/'tests/research/file_consistency.c'),'-o',str(binary)],'compile-'+arch+'.log')
 seed=out/'seed.bin';seed.write_bytes(b'A'*8197)
 subprocess.run(['cp','--sparse=always','--',str(base),str(template)],check=True);template.chmod(0o600)
 lines=['set_current_time 20260101000000',f'write {seed} /home/s3-seed.bin']
 for arch,binary in binaries.items():
  folder='riscv' if arch=='riscv64' else 'loongarch'
  lines += [f'write {binary} /{folder}/s3-file-bench',f'set_inode_field /{folder}/s3-file-bench mode 0100755']
 script=out/'debugfs.commands';script.write_text('\n'.join(lines)+'\n')
 command(['debugfs','-w','-f',str(script),str(template)],'debugfs.log')
 for name,expected in [('/home/s3-seed.bin',sha(seed)),*[(('/riscv/' if a=='riscv64' else '/loongarch/')+'s3-file-bench',sha(b)) for a,b in binaries.items()]]:
  check=out/('readback-'+Path(name).name+('-rv' if '/riscv/' in name else '-la'))
  command(['debugfs','-R',f'dump {name} {check}',str(template)],'readback-'+check.name+'.log');assert sha(check)==expected
 template_hash=sha(template);template.chmod(0o444)
 configuration={'base_image_sha256':sha(base),'research_image_sha256':template_hash,'runtime_lock_sha256':sha(root/'tests/runtime.lock.json'),
  'probe_source_sha256':sha(root/'tests/research/file_consistency.c'),'runner_sha256':sha(Path(__file__)),
  'probe_binaries':{a:sha(b) for a,b in binaries.items()},'builds':builds,'native_tools':tools,
  'runs':args.runs,'architectures':arches,'modes':modes,'iterations':16,'file_bytes':8197,'cpus':1,'memory':'1G',
  'warmup':'untimed full-file read of offline-seeded clean pages; shared-read-first also faults mappings by reading',
  'timed_region':'16 repetitions: mutate/write + fsync; buffered includes pattern generation/lseek; shared paths store 3 bytes',
  'clock':'guest CLOCK_MONOTONIC ns','host_cache':'not dropped','console_logging':'default kernel logging retained; included in guest elapsed time'}
 save(out/'configuration.json',configuration)
 for arch in arches:
  for mode in modes:
   for run in range(1,args.runs+1):
    case=out/f'{arch}-{mode}-{run}';case.mkdir();disks={}
    for role in ['root','data']:
     disk=case/(role+'.img');subprocess.run(['cp','--sparse=always','--',str(template),str(disk)],check=True);disk.chmod(0o600)
     assert sha(disk)==template_hash;disks[role]=disk
    before={role:sha(disk) for role,disk in disks.items()}
    write=vm(arch,mode,'write',disks,case/'write',builds[arch]['artifact_sha256'])
    after_write={role:sha(disk) for role,disk in disks.items()}
    read=vm(arch,mode,'read',disks,case/'read',builds[arch]['artifact_sha256'])
    correct=write['status']=='PASS' and read['status']=='PASS'
    row={'architecture':arch,'mode':mode,'run':run,'correctness':'PASS' if correct else 'FAIL',
      'performance_valid':correct and args.runs>=5,'batch_ns':write.get('batch_ns'),
      'write_evidence':str((case/'write/result.json').relative_to(root)),
      'read_evidence':str((case/'read/result.json').relative_to(root)),
      'disk_hashes_before':before,'disk_hashes_after_write':after_write,
      'disk_hashes_after_read':{role:sha(disk) for role,disk in disks.items()}}
    samples.append(row);save(case/'result.json',row)
    print(arch,mode,run,row['correctness'],flush=True)
 assert sha(template)==template_hash
except Exception as exc:failure=f'{type(exc).__name__}: {exc}'
base_unchanged=sha(base)==lock['image']['sha256']
statistics_rows=[]
for arch in arches:
 for mode in modes:
  group=[r for r in samples if r['architecture']==arch and r['mode']==mode]
  all_correct=len(group)==args.runs and all(r['correctness']=='PASS' for r in group)
  eligible=all_correct and len(group)>=5 and all(r['batch_ns'] is not None for r in group)
  values=[r['batch_ns']/16/1000 for r in group] if eligible else []
  stats={'architecture':arch,'mode':mode,'correct_samples':sum(r['correctness']=='PASS' for r in group),'total_samples':len(group),
         'performance_valid':eligible,'unit':'microseconds per iteration (batch average)',
         'median_us':statistics.median(values) if values else None,'min_us':min(values) if values else None,'max_us':max(values) if values else None,
         'relative_range':(max(values)-min(values))/statistics.median(values) if values and statistics.median(values)>0 else None}
  statistics_rows.append(stats)
status='PASS' if not failure and base_unchanged and len(samples)==len(arches)*len(modes)*args.runs and all(r['correctness']=='PASS' for r in samples) else 'PARTIAL'
result={'status':status,'task':'S3-03','failure':failure,'base_image_unchanged':base_unchanged,'configuration':configuration,
 'samples':samples,'statistics':statistics_rows,'sample_count':len(samples),'qemu_sessions':len(samples)*2,
 'small_run_diagnostic_only':args.runs<5,'core_kernel_modified':False,'scope':'LOCAL_QEMU_FILE_CONSISTENCY_NOT_POWER_LOSS_OR_PERFORMANCE_IMPROVEMENT'}
save(out/'result.json',result)
import csv
with (out/'measurements.csv').open('w',newline='') as stream:
 fields=['architecture','mode','run','correctness','performance_valid','batch_ns','write_evidence','read_evidence']
 writer=csv.DictWriter(stream,fieldnames=fields,extrasaction='ignore');writer.writeheader();writer.writerows(samples)
print(f'{status}: S3-03 isolated experiments; {out.relative_to(root)}',flush=True)
if failure:print(failure)
raise SystemExit(0 if status=='PASS' else 1)
