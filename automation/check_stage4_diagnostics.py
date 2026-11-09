#!/usr/bin/env python3
"""Finite diagnosis only: ordinary sync boundary and first startup read, baseline vs pool."""
from pathlib import Path
import datetime as dt,hashlib,importlib.util,json,os,re,selectors,shutil,subprocess,time
ROOT=Path(__file__).resolve().parents[1]
def sha(p):
 h=hashlib.sha256()
 with p.open('rb')as f:
  for b in iter(lambda:f.read(8*1024*1024),b''):h.update(b)
 return h.hexdigest()
def main():
 out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-diagnostics');out.mkdir()
 result={'status':'FAIL','scope':'PRIVATE_DIAGNOSIS_NOT_A_FIX','base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),'runs':{},'commands':[]}
 files=[n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0')if n and(ROOT/n).is_file()]
 protected={n:sha(ROOT/n)for n in files if n.startswith(('os/','hal/','third_party/'))};protected.update({n:sha(ROOT/n)for n in ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img','tests/runtime.lock.json']})
 def command(name,cmd,cwd,timeout=1200,env=None):
  with(out/(name+'.log')).open('w')as log:p=subprocess.run(cmd,cwd=cwd,env=env,stdout=log,stderr=subprocess.STDOUT,timeout=timeout)
  result['commands'].append({'argv':cmd,'cwd':str(cwd),'code':p.returncode,'log':name+'.log'});assert p.returncode==0,(name,p.returncode)
 (out/'README.md').write_text(f'''# Finite diagnosis, not repair\nLinux/WSL Bash, fixed Rust/vendor/native/QEMU/runtime plus e2fsprogs and qemu-img.\n```bash\ncd {ROOT}\npython3 automation/check_stage4_diagnostics.py\n```\nExpected PASS_DIAGNOSIS_COMPLETE/0 when all observations collected; does not mean sync correctness or startup passed. Two private profiles (original drivers, pool with trace-only changes), both architectures, 2-device ordinary sync fresh32MiB and 1/3-device startup comparison. Same root image and pre-VFS flow. Trace only first failed read, no retry/repair/expansion. Normal unmount/shutdown; closed images checked readonly. All writable nodes private qcow2, protected source/image hashes preserved. Build1200s; run30s; offline60s. Root mounting chooses a 1GiB backing by size, never the fresh32MiB disk in the 3-device comparison. x0=root, x1=fresh32MiB, x2=root; on RV buses0/1/3 with NIC bus2, matching the historical 3-device harness. raw->blkdebug(/dev/null)->qcow2 matches the previous error harness, with no injected faults.\n''')
 try:
  lock=json.loads((ROOT/'tests/runtime.lock.json').read_text());base=ROOT/lock['image']['repository_path'];assert sha(base)==lock['image']['sha256']
  spec=importlib.util.spec_from_file_location('diag',ROOT/'tests/prototypes/s4_diagnostics/apply_overlay.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
  for profile in ['baseline','pool']:
   sandbox=out/profile;sandbox.mkdir();manifest={}
   for n in files:
    p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(ROOT/n,p);manifest[n]=sha(p)
   (out/(profile+'-source.json')).write_text(json.dumps(manifest,indent=2)+'\n')
   for n in ['vendor','.cache/chronix-vendor.tar.xz','.cache/native/downloads','.cache/native/toolchains']:
    p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);p.symlink_to(ROOT/n,target_is_directory=(ROOT/n).is_dir())
   m.apply(sandbox,ROOT/'tests/prototypes/s4_diagnostics',profile,out/(profile+'.patch'))
   env={**os.environ,'CARGO_HOME':str(out/(profile+'-cargo')),'ALPHAOS_OFFLINE':'1','ALPHAOS_SMP':'0','RUSTUP_TOOLCHAIN':'nightly-2025-01-18'}
   command(profile+'-make-test',['make','test'],sandbox,env=env)
   for arch in ['riscv64','loongarch64']:
    cfg=lock['architectures'][arch];qemu=Path(shutil.which(cfg['qemu_command']));assert sha(qemu)==cfg['qemu_sha256']
    if arch=='riscv64':
     f=lock['architectures']['riscv64']['firmware'];dst=sandbox/f['repository_path'];dst.parent.mkdir(parents=True,exist_ok=True);dst.symlink_to(ROOT/f['repository_path'])
    for count in [2,1,3]:
     name=f'{profile}-{arch}-{count}dev';fresh=out/(name+'-fresh.img')
     if count!=1:
      with fresh.open('wb')as f:f.truncate(32*1024*1024)
      command(name+'-mkfs',['mke2fs','-q','-F','-t','ext4','-b','4096','-I','256','-N','1024','-O','none,has_journal,ext_attr,resize_inode,dir_index,filetype,extent,64bit,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum','-U','12345678-1234-5678-9abc-123456789abc',str(fresh)],out,60)
     argv=[str(qemu)];skip=False
     for a in cfg['arguments']:
      if skip:skip=False;continue
      if a in ['-drive','-device','-netdev']:skip=True;continue
      argv.append(a.format(root=sandbox,main_disk=base,data_disk=base))
     disks=[]
     for i in range(count):
      backing=fresh if count!=1 and i==1 else base;disk=out/(name+f'-x{i}.qcow2');disks.append(disk)
      command(name+f'-image{i}',['qemu-img','create','-f','qcow2','-F','raw','-b',str(backing),str(disk)],out,60)
      argv+=['-blockdev',json.dumps({'driver':'raw','node-name':f'x{i}','file':{'driver':'blkdebug','config':'/dev/null','image':{'driver':'qcow2','file':{'driver':'file','filename':str(disk)}}}}),'-device',(f'virtio-blk-device,drive=x{i},bus=virtio-mmio-bus.{3 if i==2 else i}'if arch=='riscv64'else f'virtio-blk-pci,drive=x{i}')]
     argv+=['-netdev','user,id=net0','-device',(f'virtio-net-device,bus=virtio-mmio-bus.2,netdev=net0'if arch=='riscv64'else'virtio-net-pci,netdev=net0')]
     events=out/(name+'-trace-events');events.write_text('virtqueue*\nvirtio_queue_notify\nvirtio_blk*\n');argv+=['-trace',f'events={events},file={out/(name+"-qemu-trace.log")}']
     raw=bytearray();proc=subprocess.Popen(argv,stdout=subprocess.PIPE,stderr=subprocess.STDOUT);sel=selectors.DefaultSelector();sel.register(proc.stdout,selectors.EVENT_READ)
     try:
      with(out/(name+'-serial.log')).open('wb')as serial:
       deadline=time.monotonic()+30
       while time.monotonic()<deadline:
        for key,_ in sel.select(.2):
         data=os.read(key.fileobj.fileno(),65536)
         if data:raw.extend(data);serial.write(data);serial.flush()
        plain=re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]',b'',bytes(raw)).decode(errors='replace').replace('\r','')
        if 'panicked' in plain:raise RuntimeError(name+' panicked')
        if re.search(r'S4_DIAG_DONE [^\n]*\n',plain):break
        if proc.poll()is not None:raise RuntimeError(name+' early exit')
       else:
        proc.terminate();proc.wait(timeout=10)
        result['runs'][name]={'status':'OBSERVED_FIRST_REQUEST_TIMEOUT','observations':re.findall(r'S4_DIAG_[^\n]+',plain),'command':argv,'code':proc.returncode}
        continue
      code=proc.wait(timeout=10);assert code==0
      result['runs'][name]={'observations':re.findall(r'S4_DIAG_[^\n]+',plain),'command':argv,'code':code,'kernel_sha256':sha(sandbox/('kernel-rv'if arch=='riscv64'else'kernel-la')),'status':'OBSERVED','shell':'NOT_RUN_SAME_PRE_VFS_FLOW'}
     finally:
      if proc.poll()is None:proc.terminate();proc.wait(timeout=10)
     if 'mount_ok=1'in plain:
      closed=out/(name+'-closed.img');idx=1 if count==2 else (2 if count==3 and arch=='riscv64' else 0)
      command(name+'-convert',['qemu-img','convert','-f','qcow2','-O','raw',str(disks[idx]),str(closed)],out,60)
      before=sha(closed);command(name+'-fsck',['e2fsck','-fn',str(closed)],out,60);assert sha(closed)==before
      result['runs'][name]['closed_sha256']=before;result['runs'][name]['offline_fsck']='PASS_READ_ONLY'
   (out/'result.json').write_text(json.dumps(result,indent=2)+'\n')
  assert len(result['runs'])==12;result['status']='PASS_DIAGNOSIS_COMPLETE'
 except Exception as e:result['failure']=repr(e)
 after={n:sha(ROOT/n)for n in protected};assert after==protected
 result['protected_unchanged']=True;(out/'protected.json').write_text(json.dumps(protected,indent=2)+'\n');(out/'result.json').write_text(json.dumps(result,indent=2)+'\n');print(result['status'],out.relative_to(ROOT),result.get('failure',''),flush=True)
 return 0 if result['status']=='PASS_DIAGNOSIS_COMPLETE'else 1
if __name__=='__main__':raise SystemExit(main())
