#!/usr/bin/env python3
"""Private real user-entry repairs and controlled B file prototype."""
from pathlib import Path
import datetime as dt,hashlib,importlib.util,json,os,re,selectors,shutil,subprocess,time,sys
ROOT=Path(__file__).resolve().parents[1]
def sha(p):
 h=hashlib.sha256()
 with p.open('rb')as f:
  for b in iter(lambda:f.read(8*1024*1024),b''):h.update(b)
 return h.hexdigest()
def main():
 out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-file-sync');out.mkdir();print(out,flush=True)
 result={'status':'FAIL','startedUtc':dt.datetime.now(dt.timezone.utc).isoformat(),'runs':{},'commands':[]}
 files=[n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0')if n and(ROOT/n).is_file()]
 protected={n:sha(ROOT/n)for n in files if n.startswith(('os/','hal/','third_party/'))};protected.update({n:sha(ROOT/n)for n in ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img']})
 def cmd(name,args,cwd=ROOT,timeout=1200,env=None):
  with(out/(name+'.log')).open('w')as f:p=subprocess.run(args,cwd=cwd,stdout=f,stderr=subprocess.STDOUT,timeout=timeout,env=env)
  result['commands'].append({'argv':list(map(str,args)),'cwd':str(cwd),'code':p.returncode});assert p.returncode==0,(name,p.returncode)
 try:
  sandbox=out/'sandbox';sandbox.mkdir()
  for n in files:
   p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(ROOT/n,p)
  (out/'source.json').write_text(json.dumps({n:sha(ROOT/n) for n in files},indent=2))
  for n in ['vendor','.cache/chronix-vendor.tar.xz','.cache/native/downloads','.cache/native/toolchains','.cache/runtime/fw_dynamic.bin']:
   p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);p.symlink_to(ROOT/n,target_is_directory=(ROOT/n).is_dir())
  spec=importlib.util.spec_from_file_location('overlay',ROOT/'tests/prototypes/s4_file_sync/apply_overlay.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);m.apply(sandbox,ROOT/'tests/prototypes/s4_file_sync',out/'patch.diff')
  env={**os.environ,'CARGO_HOME':str(out/'cargo'),'ALPHAOS_OFFLINE':'1','ALPHAOS_SMP':'0','RUSTUP_TOOLCHAIN':'nightly-2025-01-18'}
  cmd('make-test',['make','test'],sandbox,env=env)
  lock=json.loads((ROOT/'tests/runtime.lock.json').read_text());base=ROOT/lock['image']['repository_path'];assert sha(base)==lock['image']['sha256']
  tools=json.loads((ROOT/'.cache/native/toolchains.json').read_text())
  template=out/'template.img';cmd('copy-template',['cp','--sparse=always',str(base),str(template)]);template.chmod(0o600)
  seed=out/'seed';seed.write_bytes(b'Q'*4096);lines=[f'write {seed} /home/s4-page']
  for arch in ['riscv64','loongarch64']:
   binary=out/arch;compiler=ROOT/tools[arch]['compiler'];flags=['-march=rv64gc','-mabi=lp64d']if arch=='riscv64'else['-mabi=lp64d','-mno-lsx','-mno-lasx']
   cmd('user-'+arch,[str(compiler),'-static','-O2','-fno-pie','-no-pie',*flags,str(sandbox/'tests/prototypes/s4_file_sync/user.c'),'-o',str(binary)])
   folder='riscv'if arch=='riscv64'else'loongarch';lines +=[f'write {binary} /{folder}/s4-file-sync',f'set_inode_field /{folder}/s4-file-sync mode 0100755']
  script=out/'debugfs.cmd';script.write_text('\n'.join(lines)+'\n');cmd('prepare-image',['debugfs','-w','-f',str(script),str(template)])
  for arch in ['riscv64','loongarch64']:
   folder='riscv'if arch=='riscv64'else'loongarch';check=out/('readback-'+arch)
   cmd('verify-image-'+arch,['debugfs','-R',f'dump /{folder}/s4-file-sync {check}',str(template)]);assert sha(check)==sha(out/arch)
  for arch in ['riscv64','loongarch64']:
   cfg=lock['architectures'][arch];exe=Path(shutil.which(cfg['qemu_command']));assert sha(exe)==cfg['qemu_sha256']
   for layout in ['original','reordered']:
    name=arch+'-'+layout;argv=[str(exe)];skip=False
    for a in cfg['arguments']:
     if skip:skip=False;continue
     if a in ['-drive','-device','-netdev']:skip=True;continue
     argv.append(a.format(root=sandbox,main_disk=base,data_disk=base))
    for i in range(3):
     disk=out/(name+f'-{i}.qcow2');cmd(name+f'-disk{i}',['qemu-img','create','-f','qcow2','-F','raw','-b',str(template),str(disk)])
     bus=([0,1,3]if layout=='original'else[3,0,1])[i]
     argv+=['-blockdev',json.dumps({'driver':'qcow2','node-name':f'x{i}','file':{'driver':'file','filename':str(disk)}}),'-device',f'virtio-blk-device,drive=x{i},bus=virtio-mmio-bus.{bus}'if arch=='riscv64'else f'virtio-blk-pci,drive=x{i}']
    argv+=['-netdev','user,id=net0','-device','virtio-net-device,bus=virtio-mmio-bus.2,netdev=net0'if arch=='riscv64'else'virtio-net-pci,netdev=net0']
    raw=bytearray();proc=subprocess.Popen(argv,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT);sel=selectors.DefaultSelector();sel.register(proc.stdout,selectors.EVENT_READ)
    row={'command':argv,'status':'FAIL','kernelSha256':sha(sandbox/('kernel-rv'if arch=='riscv64'else'kernel-la'))};result['runs'][name]=row
    try:
     with(out/(name+'.serial')).open('wb')as f:
      sent=False;deadline=time.monotonic()+60
      while time.monotonic()<deadline:
       for key,_ in sel.select(.2):
        data=os.read(key.fileobj.fileno(),65536)
        if data:raw.extend(data);f.write(data);f.flush()
       text=re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]',b'',raw).decode(errors='replace').replace('\r','')
       if 'panicked' in text:raise RuntimeError(name+' panic')
       if not sent and re.search(r'(?:^|\n)/ #\s*$',text):
        folder='riscv'if arch=='riscv64'else'loongarch';proc.stdin.write(f'/sdcard/{folder}/s4-file-sync; echo S4_USER_EXIT:$?\n'.encode());proc.stdin.flush();sent=True
       if re.search(r'^S4_USER_EXIT:0\s*$',text,re.M):row['status']='PASS';break
       if re.search(r'^S4_USER_EXIT:[1-9]',text,re.M):raise RuntimeError(name+' user failure')
      else:raise RuntimeError(name+' timeout')
     assert 'S4_USER_METADATA_PASS'in text
     row['observations']=re.findall(r'S4_[^\n]+',text)
    finally:
     proc.terminate();proc.wait(timeout=10);row['termination']='host-terminate-after-observation-not-unmount'
  result['status']='PASS_PRIVATE_USER_REPAIRS'
 except Exception as e:result['failure']=repr(e)
 result['protectedUnchanged']={n:sha(ROOT/n)for n in protected}==protected;assert result['protectedUnchanged']
 result['finishedUtc']=dt.datetime.now(dt.timezone.utc).isoformat();(out/'result.json').write_text(json.dumps(result,indent=2)+'\n');print(result['status'],result.get('failure',''),flush=True)
 return 0 if result['status'].startswith('PASS')else 1
if __name__=='__main__':sys.exit(main())
