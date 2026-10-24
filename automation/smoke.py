#!/usr/bin/env python3
from pathlib import Path
import subprocess, os, json, datetime, hashlib
root=Path(__file__).resolve().parents[1]
binary=root/'target/riscv64gc-unknown-none-elf/release/kernel'
stamp=datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
out=root/'tests/results'/stamp
out.mkdir(parents=True)
cmd=[os.environ.get('KERNEL_QEMU_RV','qemu-system-riscv64'),'-machine','virt','-m','128M','-smp','1','-nographic','-monitor','none','-bios','default','-kernel',str(binary)]
status='FAIL'
code=None
try:
    r=subprocess.run(cmd,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=20)
    log=r.stdout.decode(errors='replace'); code=r.returncode
    markers=['KERNEL_BOOT_OK','KERNEL_SELFTEST_OK','KERNEL_SHUTDOWN_OK']
    if code == 0 and all(m in log for m in markers) and 'KERNEL_PANIC' not in log:
        status='PASS'
except subprocess.TimeoutExpired as e:
    log=(e.stdout or b'').decode(errors='replace'); status='TIMEOUT'
(out/'serial.log').write_text(log)
source=hashlib.sha256()
inputs=list((root/'src').rglob('*'))+[root/n for n in ['Cargo.toml','Cargo.lock','build.rs','rust-toolchain.toml','.cargo/config.toml']]
for p in sorted(inputs):
    if p.is_file():
        source.update(str(p.relative_to(root)).encode()); source.update(p.read_bytes())
result={'status':status,'suite':'self-smoke-v1','command':cmd,'exit_code':code,'source_sha256':source.hexdigest(),'kernel_sha256':hashlib.sha256(binary.read_bytes()).hexdigest(),'rustc':subprocess.check_output(['rustc','--version'],text=True).strip(),'qemu':subprocess.check_output([cmd[0],'--version'],text=True).splitlines()[0]}
(out/'result.json').write_text(json.dumps(result,indent=2)+'\n')
print(status, out)
if status != 'PASS': print(log)
raise SystemExit(0 if status=='PASS' else 1)
