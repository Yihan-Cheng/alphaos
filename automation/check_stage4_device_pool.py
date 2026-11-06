#!/usr/bin/env python3
"""Audit real device error propagation and request allocations in private kernels.

No reclaim batch or B gate is started. Production sources remain unchanged.
"""
from pathlib import Path
import datetime as dt
import hashlib
import importlib.util
import json
import os
import re
import selectors
import shutil
import subprocess
import time

ROOT=Path(__file__).resolve().parents[1]
PROTO=ROOT/'tests/prototypes/s4_device_pool'

def sha(path):
    h=hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda:f.read(8*1024*1024),b''):h.update(chunk)
    return h.hexdigest()

def check_ffi(out, sandbox):
    records=[]
    template=(ROOT/'tests/prototypes/s4_device/ffi_tests.rs').read_text()
    for label,source in [('baseline',ROOT),('patched',sandbox)]:
        host=out/f'ffi-{label}.rs'
        host.write_text(template.replace('@BINDINGS@',str(source/'third_party/lwext4_rust/src/bindings.rs')).replace('@BLOCKDEV@',str(source/'third_party/lwext4_rust/src/blockdev.rs')))
        binary=out/f'ffi-{label}'
        build=['rustc','+nightly-2025-01-18','--edition=2021','--test',str(host),'-o',str(binary)]
        with (out/f'ffi-{label}-build.log').open('w') as log:
            subprocess.run(build,stdout=log,stderr=subprocess.STDOUT,check=True)
        env={**os.environ}
        if label=='baseline':env['S4_EXPECT_OLD_SHORT_SUCCESS']='1'
        with (out/f'ffi-{label}-run.log').open('w') as log:
            subprocess.run([str(binary),'--nocapture'],env=env,stdout=log,stderr=subprocess.STDOUT,check=True)
        records.append({'source':label,'cases':10,'status':'PASS_EXPECTED_OLD_COUNTEREXAMPLE' if label=='baseline' else 'PASS_FULL_COUNT_REQUIRED','source_sha256':sha(source/'third_party/lwext4_rust/src/blockdev.rs'),'build':build})
    return records

def main():
    out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-device-pool')
    out.mkdir();sandbox=out/'sandbox';sandbox.mkdir()
    names=sorted({n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0') if n and (ROOT/n).is_file()})
    protected=[n for n in names if n.startswith(('os/','hal/','third_party/'))]
    protected += ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img','tests/runtime.lock.json']
    before={n:sha(ROOT/n) for n in protected}
    result={'status':'FAIL','date':dt.datetime.now(dt.timezone(dt.timedelta(hours=8))).date().isoformat(),'timezone':'Asia/Shanghai','scope':'PRIVATE_KERNEL_A_COMPLETE_REQUEST_POOL_ONLY',
            'base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),
            'commands':[],'runs':{},'gates':{a:{g:'NOT_RUN' for g in ['G-B1','G-B2','G-B3']} for a in ['riscv64','loongarch64']}}
    (out/'README.md').write_text(f"""# S4-02 A bounded complete-request prototype
Linux/WSL Bash; locked Rust/vendor/native/QEMU/runtime prerequisites from docs/02.
```bash
cd {ROOT}
python3 automation/check_stage4_device_pool.py
```
Expected PASS/0: private source export/patch, actual FFI-count comparison, make test, RV64/LA64 each normal, blkdebug finite-error, and real no-FLUSH advertised configuration runs.
Only private qcow2 overlays may be written (explicit blockdev nodes); backing locked image hash checked, global -snapshot retained. Rule files and commands are recorded.
Each kernel request window refuses both heap/physical-frame allocation, counts attempts, validates actual submitted/completed chains and data. Tests include 4096B C sector splitting, ordinary quota saturation/recovery direct descriptor partition, finite actual write/flush EIO, caller cancellation and owner completion, rejection before submission.
No real reclaim/C recovery barrier, FileState, user syscall cancellation, IRQ-based async storage completion, B gates or production integration. Build1200s, serial60s per wait.
""")
    def command(label,argv,cwd=sandbox,timeout=1200,env=None):
        log=out/(label+'.log')
        with log.open('w') as f:p=subprocess.run(argv,cwd=cwd,env=env,stdout=f,stderr=subprocess.STDOUT,timeout=timeout)
        result['commands'].append({'argv':argv,'cwd':str(cwd),'exit_code':p.returncode,'log':str(log.relative_to(ROOT))})
        if p.returncode:raise RuntimeError(f'{label} failed with {p.returncode}')
    try:
        manifest={}
        for n in names:
            dst=sandbox/n;dst.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(ROOT/n,dst);manifest[n]=sha(dst)
        (out/'source-export.json').write_text(json.dumps(manifest,ensure_ascii=False,indent=2)+'\n')
        result['source_sha256']=manifest
        for n in ['vendor','.cache/chronix-vendor.tar.xz','.cache/native/downloads','.cache/native/toolchains']:
            dst=sandbox/n;dst.parent.mkdir(parents=True,exist_ok=True);dst.symlink_to(ROOT/n,target_is_directory=(ROOT/n).is_dir())
        spec=importlib.util.spec_from_file_location('device_overlay',PROTO/'apply_overlay.py');module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
        module.apply(sandbox,PROTO,out/'patch.diff')
        result['ffi_counts']=check_ffi(out,sandbox)
        env={**os.environ,'CARGO_HOME':str(out/'cargo-home'),'ALPHAOS_OFFLINE':'1','ALPHAOS_SMP':'0','RUSTUP_TOOLCHAIN':'nightly-2025-01-18'}
        command('make-test',['make','test'],env=env)
        lock=json.loads((ROOT/'tests/runtime.lock.json').read_text());base=ROOT/lock['image']['repository_path']
        assert sha(base)==lock['image']['sha256']
        for arch in ['riscv64','loongarch64']:
            cfg=lock['architectures'][arch];qemu=Path(shutil.which(cfg['qemu_command']))
            assert sha(qemu)==cfg['qemu_sha256']
            fw=lock['architectures']['riscv64']['firmware']
            if arch=='riscv64':
                dst=sandbox/fw['repository_path'];dst.parent.mkdir(parents=True,exist_ok=True);dst.symlink_to(ROOT/fw['repository_path'])
                assert sha(dst)==fw['sha256']
            for mode in ['normal','finite-errors','no-flush']:
                runid=arch+'-'+mode
                conf=out/(runid+'-blkdebug.conf')
                sectors=[0,1,base.stat().st_size//512-1]
                rules=''
                if mode=='finite-errors':
                    for sector in sectors:
                        rules+=f'[inject-error]\nevent = "write_aio"\nerrno = "5"\niotype = "write"\nsector = "{sector}"\nonce = "on"\n\n'
                    rules+='[inject-error]\nevent = "flush_to_disk"\nerrno = "5"\niotype = "flush"\nonce = "on"\n'
                conf.write_text(rules)
                argv=[str(qemu)];skip=False
                for arg in cfg['arguments']:
                    if skip:skip=False;continue
                    if arg=='-drive':skip=True;continue
                    argv.append(arg.format(root=sandbox,main_disk=base,data_disk=base))
                for d in ['x0','x1']:
                    overlay=out/(runid+'-'+d+'.qcow2')
                    command(runid+'-'+d+'-image',['qemu-img','create','-f','qcow2','-F','raw','-b',str(base),str(overlay)],cwd=out,timeout=60)
                    node={'driver':'raw','node-name':d,'file':{'driver':'blkdebug','config':str(conf),'image':{'driver':'qcow2','file':{'driver':'file','filename':str(overlay)}}}}
                    argv+=['-blockdev',json.dumps(node)]
                if mode=='no-flush':
                    argv=[a+',write-cache=off,config-wce=off,x-enable-wce-if-config-wce=off' if a.startswith(('virtio-blk-device,','virtio-blk-pci,')) else a for a in argv]
                # Explicit blockdev nodes write only new private qcow2 overlays; -snapshot is retained.
                assert '-snapshot' in argv and argv[argv.index('-smp')+1]=='1'
                raw=bytearray();proc=None
                try:
                    proc=subprocess.Popen(argv,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
                    selector=selectors.DefaultSelector();selector.register(proc.stdout,selectors.EVENT_READ)
                    with (out/f'{runid}-serial.log').open('wb') as serial:
                        def plain():return re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]',b'',bytes(raw)).decode(errors='replace').replace('\r','')
                        def wait(predicate):
                            until=time.monotonic()+60
                            while time.monotonic()<until:
                                text=plain()
                                if re.search(r'panicked|KERNEL_PANIC|kernel panic',text,re.I):raise RuntimeError(f'{runid} kernel panic')
                                if predicate(text):return text
                                if proc.poll() is not None:raise RuntimeError(f'{runid} QEMU exited {proc.returncode}')
                                for key,_ in selector.select(.2):
                                    data=os.read(key.fileobj.fileno(),65536)
                                    if data:raw.extend(data);serial.write(data);serial.flush()
                            raise TimeoutError(f'{runid} serial condition timeout')
                        prefix='S4_POOL_NO_FLUSH_PASS' if mode=='no-flush' else 'S4_POOL_PASS'
                        text=wait(lambda t:re.search(prefix+r' [^\n]*complete_requests=1\n',t) and re.search(r'(?:^|\n)/ #',t))
                        markers=re.findall(prefix+r' [^\n]+',text);assert len(markers)==1
                        metrics={k:int(v) for k,v in re.findall(r'(\w+)=(\d+)',markers[0])}
                        if mode=='no-flush':
                            assert metrics['flush_rejected']==95
                        else:
                            assert metrics['injected_write_eio']==(3 if mode=='finite-errors' else 0)
                            assert metrics['flush_eio']==(1 if mode=='finite-errors' else 0)
                        windows=[]
                        for label,fields in re.findall(r'S4_POOL_WINDOW label=(\w+) ([^\n]+)',text):
                            record={'label':label,**{k:int(v) for k,v in re.findall(r'(\w+)=(-?\d+)',fields)}}
                            assert record['heap_attempts']==record['frame_attempts']==0
                            assert record['submitted']==record['completed']
                            windows.append(record)
                        assert len(windows)==(1 if mode=='no-flush' else 11) and 'S4_POOL_GUARDS_PASS heap_denied=1 frames_denied=1' in text
                        proc.stdin.write(b'echo S4_POOL_SHELL_OK\n');proc.stdin.flush();wait(lambda t:'S4_POOL_SHELL_OK' in t.splitlines())
                    result['runs'][runid]={'status':'PASS_COMPLETE_REQUEST_POOL_REAL_IO_ONLY','command':argv,'marker':markers[0],'metrics':metrics,'windows':windows,
                        'serial':str((out/f'{runid}-serial.log').relative_to(ROOT)),'post_probe_user_shell':'PASS','private_overlays':True,'kernel_sha256':sha(sandbox/('kernel-rv' if arch=='riscv64' else 'kernel-la'))}
                finally:
                    if proc is not None and proc.poll() is None:proc.terminate();proc.wait(timeout=10)
                    if proc is not None:result.setdefault('termination',{})[runid]={'code':proc.returncode,'reason':'host termination after probe/shell or failure'}
        result['status']='PASS'
    except Exception as exc:result['failure']=f'{type(exc).__name__}: {exc}'
    after={n:sha(ROOT/n) for n in protected};result['production_unchanged']=before==after
    if before!=after:result['status']='FAIL'
    (out/'protected.json').write_text(json.dumps({'before':before,'after':after},indent=2)+'\n')
    (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(f"{result['status']}: isolated complete request block pool; {out.relative_to(ROOT)}")
    if result.get('failure'):print(result['failure'])
    return 0 if result['status']=='PASS' else 1

if __name__=='__main__':raise SystemExit(main())
