#!/usr/bin/env python3
"""Independent real U-mode G-B1 single-page prototype. No backend/driver changes."""
from pathlib import Path
import datetime as dt,difflib,hashlib,json,os,re,selectors,shutil,subprocess,time
ROOT=Path(__file__).resolve().parents[1]
def sha(p):return hashlib.sha256(p.read_bytes()).hexdigest()
def main():
 out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-gb1');out.mkdir();sandbox=out/'sandbox';sandbox.mkdir()
 result={'status':'FAIL','scope':'G-B1_SINGLE_PAGE_USER_MODE_PRIVATE_KERNEL','base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),'runs':{}}
 files=[n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0')if n and(ROOT/n).is_file()]
 manifest={n:sha(ROOT/n)for n in files};protected={n:h for n,h in manifest.items()if n.startswith(('os/','hal/','third_party/'))}
 (out/'source.json').write_text(json.dumps(manifest,indent=2)+'\n');(out/'README.md').write_text(f'''# G-B1 isolated single-page actual U-mode probe\nLinux/WSL Bash; fixed Rust/vendor/native/QEMU/firmware.\n```bash\ncd {ROOT}\npython3 automation/check_stage4_gb1.py\n```\nExpected PASS/0: make test, each architecture QEMU single CPU, read-first then write/reprotect6 rounds, actual user trap -> notice before grant -> store -> snapshot/complete. Negative no-reprotection control. No disks, FileState, aliases, concurrent snapshot or device dependency; G-B2/3 remain NOT_RUN. All source changes private. Build1200s, runtime60s.\n''')
 try:
  for n in files:
   p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(ROOT/n,p)
  for n in ['vendor','.cache/chronix-vendor.tar.xz','.cache/native/downloads','.cache/native/toolchains']:
   p=sandbox/n;p.parent.mkdir(parents=True,exist_ok=True);p.symlink_to(ROOT/n,target_is_directory=(ROOT/n).is_dir())
  old={}
  def edit(n,a,b):
   p=sandbox/n;s=p.read_text();old[n]=s;assert s.count(a)==1;p.write_text(s.replace(a,b))
  edit('os/src/main.rs','        hal::trap::init();       ','        hal::trap::init();\n        s4_gb1::run();')
  p=sandbox/'os/src/main.rs';p.write_text(p.read_text().replace('mod executor;','mod executor;\nmod s4_gb1;'))
  edit('os/src/mm/vm/uvm.rs','    pub fn get_page_table(&self) -> &PageTable {','    pub fn s4_page_table_mut(&mut self)->&mut PageTable{&mut self.page_table}\n    pub fn get_page_table(&self) -> &PageTable {')
  n='os/src/s4_gb1.rs';old[n]='';shutil.copy2(ROOT/'tests/prototypes/s4_gb1/kernel_probe.rs',sandbox/n)
  patch=[]
  for n,a in old.items():
   for l in difflib.unified_diff(a.splitlines(True),(sandbox/n).read_text().splitlines(True),fromfile='a/'+n if a else '/dev/null',tofile='b/'+n):patch.append(l if l.endswith('\n')else l+'\n\\ No newline at end of file\n')
  (out/'patch.diff').write_text(''.join(patch))
  env={**os.environ,'CARGO_HOME':str(out/'cargo'),'ALPHAOS_OFFLINE':'1','ALPHAOS_SMP':'0','RUSTUP_TOOLCHAIN':'nightly-2025-01-18'}
  with(out/'make-test.log').open('w')as log:p=subprocess.run(['make','test'],cwd=sandbox,env=env,stdout=log,stderr=subprocess.STDOUT,timeout=1200)
  assert p.returncode==0;result['make_test']='PASS_PRIVATE_HOST3_AND_DUAL_ARCH_BUILDS'
  lock=json.loads((ROOT/'tests/runtime.lock.json').read_text())
  for arch in ['riscv64','loongarch64']:
   cfg=lock['architectures'][arch];qemu=Path(shutil.which(cfg['qemu_command']));assert sha(qemu)==cfg['qemu_sha256']
   if arch=='riscv64':
    f=cfg['firmware'];p=sandbox/f['repository_path'];p.parent.mkdir(parents=True,exist_ok=True);p.symlink_to(ROOT/f['repository_path'])
   args=[str(qemu)];skip=False
   for a in cfg['arguments']:
    if skip:skip=False;continue
    if a in ['-drive','-device','-netdev']:skip=True;continue
    args.append(a.format(root=sandbox,main_disk='',data_disk=''))
   proc=subprocess.Popen(args,stdout=subprocess.PIPE,stderr=subprocess.STDOUT);sel=selectors.DefaultSelector();sel.register(proc.stdout,selectors.EVENT_READ);raw=bytearray()
   try:
    with(out/(arch+'-serial.log')).open('wb')as serial:
     end=time.monotonic()+60
     while time.monotonic()<end:
      for k,_ in sel.select(.2):
       b=os.read(k.fileobj.fileno(),65536)
       if b:raw.extend(b);serial.write(b);serial.flush()
      text=re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]',b'',bytes(raw)).decode(errors='replace').replace('\r','')
      if 'panicked' in text:raise RuntimeError(arch+' panic')
      if re.search(r'S4_GB1_PASS[^\n]+\n',text):break
      if proc.poll()is not None:raise RuntimeError(arch+' early exit')
     else:raise TimeoutError(arch)
    code=proc.wait(timeout=10);assert code==0
    events=re.findall(r'S4_GB1_EVENT[^\n]+',text);assert len(events)==24
    for i in range(1,7):
     rows=[l for l in events if f'round={i} 'in l];assert [re.search('event=([^ ]+)',l)[1]for l in rows]==['arm','notice','grant','snapshot-complete']
    result['runs'][arch]={'status':'PASS_G_B1_ISOLATED_SINGLE_PAGE','command':args,'events':events,'control':re.findall(r'S4_GB1_CONTROL[^\n]+',text),'marker':re.findall(r'S4_GB1_PASS[^\n]+',text)[0],'code':code,'kernel_sha256':sha(sandbox/('kernel-rv'if arch=='riscv64'else'kernel-la'))}
   finally:
    if proc.poll()is None:proc.terminate();proc.wait(timeout=10)
  result['status']='PASS';result['G-B2']='NOT_RUN';result['G-B3']='NOT_RUN'
 except Exception as e:result['failure']=repr(e)
 result['protected_unchanged']=all(sha(ROOT/n)==h for n,h in protected.items());assert result['protected_unchanged'];(out/'result.json').write_text(json.dumps(result,indent=2)+'\n');print(result['status'],out.relative_to(ROOT),result.get('failure',''),flush=True)
 return 0 if result['status']=='PASS'else 1
if __name__=='__main__':raise SystemExit(main())
