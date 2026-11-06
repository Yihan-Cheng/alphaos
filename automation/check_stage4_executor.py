#!/usr/bin/env python3
"""Build/run the reserved recovery dispatch hook in a private single-CPU kernel export.

The in-kernel backend is explicitly synthetic. This is not ext4 recovery or a B gate.
"""
from pathlib import Path
import datetime as dt
import difflib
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
PROTO=ROOT/'tests/prototypes/s4_executor'

def sha(path):
    h=hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda:f.read(8*1024*1024),b''):h.update(chunk)
    return h.hexdigest()

def main():
    out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-executor')
    out.mkdir();sandbox=out/'sandbox';sandbox.mkdir()
    names=sorted({n for n in subprocess.check_output(['git','ls-files','--cached','--others','--exclude-standard','-z'],cwd=ROOT).decode().split('\0') if n and (ROOT/n).is_file()})
    protected=[n for n in names if n.startswith(('os/','hal/','third_party/'))]
    protected += ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img','tests/runtime.lock.json']
    before={n:sha(ROOT/n) for n in protected}
    result={'status':'FAIL','date':dt.datetime.now(dt.timezone(dt.timedelta(hours=8))).date().isoformat(),'timezone':'Asia/Shanghai','scope':'PRIVATE_KERNEL_DISPATCH_IRQ_SYNTHETIC_BACKEND_ONLY',
            'base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),
            'commands':[],'runs':{},'gates':{a:{g:'NOT_RUN' for g in ['G-B1','G-B2','G-B3']} for a in ['riscv64','loongarch64']}}
    (out/'README.md').write_text(f'''# S4-02 执行器/时钟隔离接线验证

Linux/WSL Bash；固定Rust/vendor/musl工具链、双架构QEMU和锁定运行盘已准备。

```bash
cd {ROOT}
python3 automation/check_stage4_executor.py
```

预期PASS / 0。导出当前非忽略源码，在sandbox中覆盖调度/时钟/分配计数探针，执行make test及两架构单核QEMU。
复用预核验vendor/编译器输入，生成目录全在本证据目录；QEMU始终-snapshot，不写锁定盘。
每架构要求真实时钟IRQ驱动、32个普通内核任务繁忙和队列空闲两段推进、发起内核Future返回后继续、被测区域分配0，随后用户shell命令正常。
错误后端是明确模拟的3/12次有限错误；不测试真实ext4、用户syscall发起者取消、FileState、异步设备晚到完成或B三门槛。
source-export.json、patch.diff、make-test.log及serial日志固定输入和结果；单次构建超时1200秒，QEMU每等待点60秒。
''')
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
        spec=importlib.util.spec_from_file_location('executor_overlay',PROTO/'apply_overlay.py');module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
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
            argv=[str(qemu),*[s.format(root=sandbox,main_disk=base,data_disk=base) for s in cfg['arguments']]]
            assert '-snapshot' in argv and argv[argv.index('-smp')+1]=='1'
            raw=bytearray();proc=None
            try:
                proc=subprocess.Popen(argv,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
                selector=selectors.DefaultSelector();selector.register(proc.stdout,selectors.EVENT_READ)
                with (out/f'{arch}-serial.log').open('wb') as serial:
                    def plain():return re.sub(rb'\x1b\[[0-?]*[ -/]*[@-~]',b'',bytes(raw)).decode(errors='replace').replace('\r','')
                    def wait(predicate):
                        until=time.monotonic()+60
                        while time.monotonic()<until:
                            text=plain()
                            if re.search(r'panicked|KERNEL_PANIC|kernel panic',text,re.I):raise RuntimeError(f'{arch} kernel panic')
                            if predicate(text):return text
                            if proc.poll() is not None:raise RuntimeError(f'{arch} QEMU exited {proc.returncode}')
                            for key,_ in selector.select(.2):
                                data=os.read(key.fileobj.fileno(),65536)
                                if data:raw.extend(data);serial.write(data);serial.flush()
                        raise TimeoutError(f'{arch} serial condition timeout')
                    text=wait(lambda t:re.search(r'S4_EXECUTOR_PASS synthetic_backend=1 [^\n]*initiator_returned=1\n',t) and re.search(r'(?:^|\n)/ #',t))
                    markers=re.findall(r'S4_EXECUTOR_PASS [^\n]+',text)
                    assert len(markers)==1
                    metrics={k:int(v) for k,v in re.findall(r'(\w+)=(\d+)',markers[0])}
                    assert metrics['allocations']==0 and metrics['busy_dispatch']>0 and metrics['idle_dispatch']>0 and metrics['initiator_returned']==1
                    proc.stdin.write(b'echo S4_EXECUTOR_SHELL_OK\n');proc.stdin.flush()
                    wait(lambda t:'S4_EXECUTOR_SHELL_OK' in t.splitlines())
                result['runs'][arch]={'status':'PASS_SYNTHETIC_BACKEND_KERNEL_HOOK_ONLY','command':argv,'marker':markers[0],
                    'metrics':metrics,'serial':str((out/f'{arch}-serial.log').relative_to(ROOT)),'post_probe_user_shell':'PASS','snapshot':True,
                    'kernel_sha256':sha(sandbox/('kernel-rv' if arch=='riscv64' else 'kernel-la'))}
            finally:
                if proc is not None and proc.poll() is None:proc.terminate();proc.wait(timeout=10)
                if proc is not None:result.setdefault('termination',{})[arch]={'code':proc.returncode,'reason':'host termination after probe/shell or failure'}
        result['status']='PASS'
    except Exception as exc:result['failure']=f'{type(exc).__name__}: {exc}'
    after={n:sha(ROOT/n) for n in protected};result['production_unchanged']=before==after
    if before!=after:result['status']='FAIL'
    (out/'protected.json').write_text(json.dumps({'before':before,'after':after},indent=2)+'\n')
    (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(f"{result['status']}: isolated kernel executor/timer probe; {out.relative_to(ROOT)}")
    if result.get('failure'):print(result['failure'])
    return 0 if result['status']=='PASS' else 1

if __name__=='__main__':raise SystemExit(main())
