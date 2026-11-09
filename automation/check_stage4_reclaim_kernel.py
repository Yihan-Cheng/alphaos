#!/usr/bin/env python3
"""Run bounded empty-inode reclaim and recovery in private dual-architecture kernels.

Exercises real C/device I/O; no B gate or production integration is started.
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
PROTO=ROOT/'tests/prototypes/s4_reclaim_kernel'

def sha(path):
    h=hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda:f.read(8*1024*1024),b''):h.update(chunk)
    return h.hexdigest()

def main():
    out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-reclaim-kernel')
    out.mkdir();sandbox=out/'sandbox';sandbox.mkdir()
    names=sorted({n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0') if n and (ROOT/n).is_file()})
    protected=[n for n in names if n.startswith(('os/','hal/','third_party/'))]
    protected += ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img','tests/runtime.lock.json']
    before={n:sha(ROOT/n) for n in protected}
    result={'status':'FAIL','date':dt.datetime.now(dt.timezone(dt.timedelta(hours=8))).date().isoformat(),'timezone':'Asia/Shanghai','scope':'PRIVATE_KERNEL_EMPTY_INODE_RECLAIM_SAME_MOUNT_RECOVERY',
            'base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),
            'commands':[],'runs':{},'gates':{a:{g:'NOT_RUN' for g in ['G-B1','G-B2','G-B3']} for a in ['riscv64','loongarch64']}}
    (out/'README.md').write_text(f"""# S4-02 C barrier and empty inode actual kernel recovery
Linux/WSL Bash; locked Rust/vendor/native/QEMU/runtime inputs and mke2fs/e2fsck/qemu-img.
```bash
cd {ROOT}
python3 automation/check_stage4_reclaim_kernel.py
```
Expected PASS/0; private export only. make test then both single-CPU architectures, 4 modes each: normal, bitmap done/GDT EIO then barrier EIO, barrier-only EIO, no-FLUSH pre-mutation rejection.
Two-device terminal kernel self-test before VFS initialization: locked 1GiB disk untouched by the fixture, independent 32MiB test disk. Orderly shutdown after normal test unmount. Userspace startup not tested. Writes go only into per-case qcow2 overlays; original backing hashes preserved. Stop QEMU, convert closed test overlay, read-only e2fsck -fn (no repair).
No-FLUSH checks record/slot/token and raw bitmap/count unchanged before ordinary legacy fixture teardown, explicitly not successful no-FLUSH recovery.
Device request windows refuse heap/frame allocation; entire destructive C chain separately counts allocations and C source sites. Not FileState/complex layouts/user cancellation/B gates or production integration.
Build1200s, each serial wait60s, offline commands60s. Source manifest, full overlays/patch, native flags, logs and result.json remain in this directory.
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
            for mode_id,mode in enumerate(['normal','bitmap-then-group-and-barrier','barrier-only','no-flush']):
                runid=arch+'-'+mode
                testbase=out/(runid+'-base.img')
                with testbase.open('wb') as f:f.truncate(32*1024*1024)
                features='none,has_journal,ext_attr,resize_inode,dir_index,filetype,extent,64bit,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum'
                command(runid+'-mkfs',['mke2fs','-q','-F','-t','ext4','-b','4096','-I','256','-N','1024','-O',features,'-U','12345678-1234-5678-9abc-123456789abc',str(testbase)],cwd=out,timeout=60)
                with testbase.open('r+b') as f:f.write(b'S4RK'+bytes([mode_id]))
                conf=out/(runid+'-blkdebug.conf')
                rules='[set-state]\nevent = "flush_to_disk"\nstate = "1"\nnew_state = "2"\n\n'
                if mode_id==1:
                    rules+='[inject-error]\nevent = "write_aio"\nstate = "2"\nerrno = "5"\niotype = "write"\nsector = "8"\nonce = "on"\n\n'
                if mode_id in [1,2]:
                    rules+='[inject-error]\nevent = "flush_to_disk"\nstate = "2"\nerrno = "5"\niotype = "flush"\nonce = "on"\n'
                conf.write_text(rules)
                argv=[str(qemu)];skip=False
                for arg in cfg['arguments']:
                    if skip:skip=False;continue
                    if arg=='-drive':skip=True;continue
                    argv.append(arg.format(root=sandbox,main_disk=base,data_disk=base))
                for d in ['x0','x1']:
                    backing=testbase if d=='x1' else base
                    overlay=out/(runid+'-'+d+'.qcow2')
                    command(runid+'-'+d+'-image',['qemu-img','create','-f','qcow2','-F','raw','-b',str(backing),str(overlay)],cwd=out,timeout=60)
                    node={'driver':'raw','node-name':d,'file':{'driver':'blkdebug','config':str(conf) if d=='x1' else '/dev/null','image':{'driver':'qcow2','file':{'driver':'file','filename':str(overlay)}}}}
                    argv+=['-blockdev',json.dumps(node)]
                if mode=='no-flush':
                    argv=[a+',write-cache=off,config-wce=off,x-enable-wce-if-config-wce=off' if a.startswith(('virtio-blk-device,','virtio-blk-pci,')) and 'drive=x1' in a else a for a in argv]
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
                                if re.search(r'panicked|KERNEL_PANIC|kernel panic',text,re.I):
                                    for _ in range(5):
                                        for key,_ in selector.select(.1):
                                            data=os.read(key.fileobj.fileno(),65536)
                                            if data:raw.extend(data);serial.write(data);serial.flush()
                                    raise RuntimeError(f'{runid} kernel panic')
                                if predicate(text):return text
                                if proc.poll() is not None:raise RuntimeError(f'{runid} QEMU exited {proc.returncode}')
                                for key,_ in selector.select(.2):
                                    data=os.read(key.fileobj.fileno(),65536)
                                    if data:raw.extend(data);serial.write(data);serial.flush()
                            raise TimeoutError(f'{runid} serial condition timeout')
                        text=wait(lambda t:re.search(r'S4_RECLAIM_PASS [^\n]*complete=1\n',t))
                        markers=re.findall(r'S4_RECLAIM_PASS [^\n]+',text);assert len(markers)==1
                        metrics={k:int(v) for k,v in re.findall(r'(\w+)=(\d+)',markers[0])};assert metrics['mode']==mode_id
                        audit=re.findall(r'S4_RECLAIM_ALLOCATION_AUDIT ([^\n]+)',text);assert len(audit)==1
                        measured={k:int(v) for k,v in re.findall(r'(\w+)=(\d+)',audit[0])}
                        assert all(measured[k]==0 for k in ['chain_heap','chain_frames','c_allocations','device_heap','device_frames'])
                        assert measured['reserves']==measured['retires']==(0 if mode_id==3 else 1)
                        if mode_id in [1,2]:assert measured['barrier_errors']==1
                        if mode_id==1:assert 'label=repeat-EIO-barrier' in text
                        windows=re.findall(r'S4_RECLAIM_STATE [^\n]+',text)
                        exit_code=proc.wait(timeout=10);assert exit_code==0
                    result['runs'][runid]={'status':'PASS_REJECTION_BEFORE_MUTATION_ONLY' if mode_id==3 else 'PASS_EMPTY_INODE_KERNEL_SAME_MOUNT_RECOVERY','command':argv,'marker':markers[0],'metrics':metrics,'states':windows,'allocation_audit':measured,
                        'serial':str((out/f'{runid}-serial.log').relative_to(ROOT)),'post_probe_user_shell':'NOT_RUN_TERMINAL_KERNEL_SELF_TEST','qemu_exit_code':exit_code,'private_overlays':True,'kernel_sha256':sha(sandbox/('kernel-rv' if arch=='riscv64' else 'kernel-la'))}
                finally:
                    if proc is not None and proc.poll() is None:proc.terminate();proc.wait(timeout=10)
                    if proc is not None:result.setdefault('termination',{})[runid]={'code':proc.returncode,'reason':'orderly guest shutdown after test unmount' if proc.returncode==0 else 'failure cleanup'}
                closed=out/(runid+'-closed.img')
                command(runid+'-convert',['qemu-img','convert','-f','qcow2','-O','raw',str(out/(runid+'-x1.qcow2')),str(closed)],cwd=out,timeout=60)
                before_fsck=sha(closed)
                command(runid+'-fsck',['e2fsck','-fn',str(closed)],cwd=out,timeout=60)
                dump=out/(runid+'-replacement.bin')
                command(runid+'-content',['debugfs','-R','dump /replacement '+str(dump),str(closed)],cwd=out,timeout=60)
                assert dump.read_bytes()==bytes((i*17+91)%256 for i in range(512))
                assert sha(closed)==before_fsck
                result['runs'][runid]['fresh_process_content']='PASS_DEBUGFS_READ_ONLY_512_BYTES'
                result['runs'][runid]['offline_fsck']='PASS_READ_ONLY_AFTER_NORMAL_UNMOUNT'
                result['runs'][runid]['closed_image_sha256']=before_fsck
                result['runs'][runid]['closed_image']=str(closed.relative_to(ROOT))
        result['status']='PASS'
    except Exception as exc:result['failure']=f'{type(exc).__name__}: {exc}'
    after={n:sha(ROOT/n) for n in protected};result['production_unchanged']=before==after
    if before!=after:result['status']='FAIL'
    (out/'protected.json').write_text(json.dumps({'before':before,'after':after},indent=2)+'\n')
    (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(f"{result['status']}: isolated empty inode kernel reclaim; {out.relative_to(ROOT)}")
    if result.get('failure'):print(result['failure'])
    return 0 if result['status']=='PASS' else 1

if __name__=='__main__':raise SystemExit(main())
