#!/usr/bin/env python3
"""Real lwext4 session and fault diagnostics on newly formatted disposable host images."""
from pathlib import Path
import datetime as dt
import argparse
import time
import re
import difflib
import hashlib
import importlib.util
import json
import platform
import shutil
import subprocess

ROOT=Path(__file__).resolve().parents[1]
PROTO=ROOT/'tests/prototypes/s4_backend'
SOURCE=ROOT/'third_party/lwext4_rust/c/lwext4'


def sha(path):
    digest=hashlib.sha256()
    with path.open('rb') as stream:
        for chunk in iter(lambda:stream.read(8*1024*1024),b''):digest.update(chunk)
    return digest.hexdigest()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--recovery',action='store_true',help='run accepted minimal same-run forward-recovery matrix')
    parser.add_argument('--direct-tail',action='store_true',help='also test bounded dense direct-block final reclaim')
    parser.add_argument('--owner',action='store_true',help='also link real C recovery with reserved Rust execution slots')
    args=parser.parse_args()
    if args.owner:args.direct_tail=True
    if args.direct_tail:args.recovery=True
    started=time.monotonic()
    out=ROOT/'tests/results'/dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ-s4-backend')
    out.mkdir(parents=True)
    tracked=[n for n in subprocess.check_output(['git','ls-files','-z','os','hal','third_party/lwext4_rust'],cwd=ROOT).decode().split('\0') if n and (ROOT/n).is_file()]
    tracked += [n for n in ['kernel-rv','kernel-la','.cache/runtime/alphaos-smoke.img'] if (ROOT/n).exists()]
    before={n:sha(ROOT/n) for n in tracked}
    result={'scope':'HOST_REAL_LWEXT4_PRIVATE_PATCH_AND_DISPOSABLE_EXT4_IMAGES_NOT_KERNEL_GATES',
        'task':'S4-02-backend','base_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),
        'status':'FAIL','client_date':dt.datetime.now(dt.timezone(dt.timedelta(hours=8))).date().isoformat(),'client_timezone':'Asia/Shanghai','environment':platform.platform(),'commands':[],'cases':{},'source_sha256':{str(p.relative_to(ROOT)):sha(p) for p in PROTO.iterdir() if p.is_file()},
        'production_sha256':before,'gates':{a:{g:'NOT_RUN' for g in ['G-B1','G-B2','G-B3']} for a in ['riscv64','loongarch64']}}
    if args.owner:
        result['source_sha256'].update({str(p.relative_to(ROOT)):sha(p) for p in (ROOT/'tests/prototypes/s4_runtime').glob('*.rs')})
    result['source_sha256'].update({str(p.relative_to(ROOT)):sha(p) for p in [ROOT/'automation/check_stage4_backend.py',ROOT/'tests/prototypes/s4_interfaces/backend.h',ROOT/'docs/baseline/lwext4-source-lock.json']})
    def command(label,cmd,accepted=(0,)):
        log=out/f'{label}.log'
        with log.open('w') as stream:
            proc=subprocess.run(cmd,cwd=ROOT,stdout=stream,stderr=subprocess.STDOUT,timeout=60)
        result['commands'].append({'argv':cmd,'cwd':str(ROOT),'exit_code':proc.returncode,'log':str(log.relative_to(ROOT))})
        if proc.returncode not in accepted:raise RuntimeError(f'{label} failed with {proc.returncode}')
        return log.read_text()
    (out/'README.md').write_text(f'''# S4-02 后端会话/故障执行区域

Linux/WSL Bash，需 cc、mke2fs、e2fsck、Python3 及已核验双架构 musl GCC；不需原父盘。
两种新镜像分别使用简化 ext4 特性与当前基盘相同特性集合；普通会话完成后运行只读 e2fsck。
修改过的七个 C 单元还交叉编译为 RV64/LA64 对象，未运行架构内核。

```bash
cd {ROOT}
python3 automation/check_stage4_backend.py{' --owner' if args.owner else (' --direct-tail' if args.direct_tail else (' --recovery' if args.recovery else ''))}
```

测试编译真实固定 lwext4 源码（基线与私有会话补丁分别构建），在新建32MiB ext4盘副本上运行。
完整参数、源哈希、命令/退出状态在 result.json，各命令原始输出在 *.log，patch.diff 是实际核心差异。
默认模式仍执行旧隔离负对照，预期 PARTIAL / 1；恢复模式完整命令为 python3 automation/check_stage4_backend.py --recovery。
--recovery 执行已确认方案1的有界空 inode 原型；全部通过时 recovery_status=PASS_MINIMAL_HOST_PROTOTYPE_ONLY、退出0，后端整体仍PARTIAL。
其他正常/恢复用例失败则FAIL / 1。DIAGNOSTIC_CONFIRMED只表示旧反例复现，不是恢复通过。
恢复模式包含每镜像15种场景、关闭后只读fsck和新只读进程读回；不支持非空回收/通用修复。
--direct-tail 包含上述空inode回归，另测两镜像各13种直接尾块场景：最多12块、同inode块组、无洞且块对齐；不支持extent/间接块/xattr。
该模式成功时 tail_status=PASS_BOUNDED_DIRECT_TAIL_HOST_ONLY；完整后端仍PARTIAL；实际argv以本页命令和result.json为准。
--owner 还链接真实C后端与Rust固定任务槽，增加两镜像各5种所有权/退避场景；测量Rust开始/dispatch区域分配次数，不是内核执行器/IRQ/硬件定时器验证。
不修改生产后端/锁定盘，不运行 QEMU/三门槛。具体机器结果为准；单命令超时60秒。
''')
    try:
        command('host-cc-version',['cc','--version'])
        command('mkfs-version',['mke2fs','-V'])
        if (ROOT/'.cache/runtime/alphaos-smoke.img').exists():command('base-features-readonly',['debugfs','-R','stats',str(ROOT/'.cache/runtime/alphaos-smoke.img')])
        baseline=out/'baseline';patched=out/'patched'
        shutil.copytree(SOURCE,baseline);shutil.copytree(SOURCE,patched)
        spec=importlib.util.spec_from_file_location('overlay',PROTO/'apply_overlay.py');module=importlib.util.module_from_spec(spec);spec.loader.exec_module(module)
        module.apply(patched,PROTO,out/'patch.diff')
        command('overlay-apply-check',['git','apply','--check','--directory='+str(baseline.relative_to(ROOT)),str(out/'patch.diff')])
        flags=['-std=gnu11','-O1','-g','-DCONFIG_USE_DEFAULT_CFG=1','-DCONFIG_HAVE_OWN_ERRNO=0',
               '-DCONFIG_HAVE_OWN_ASSERT=0','-DCONFIG_BLOCK_DEV_CACHE_SIZE=16','-DCONFIG_DEBUG_ASSERT=0','-DCONFIG_DEBUG_PRINTF=0',
               '-Wall','-Wextra','-Werror=implicit-function-declaration','-Wno-unused-parameter']
        for kind,src,test in [('baseline',baseline,'unpatched_probe.c'),('patched',patched,'backend_tests.c')]:
            command(kind+'-build',['cc',*flags,'-I'+str(src/'include'),'-I'+str(src/'src'),'-I'+str(PROTO),
                *map(str,sorted((src/'src').glob('*.c'))),str(PROTO/'device.c'),str(PROTO/test),'-o',str(out/kind/'test')])
        if args.recovery:
            command('recovery-build',['cc',*flags,'-pthread','-I'+str(patched/'include'),'-I'+str(patched/'src'),'-I'+str(PROTO),
                *map(str,sorted((patched/'src').glob('*.c'))),str(PROTO/'device.c'),str(PROTO/'recovery_tests.c'),'-o',str(out/'recovery-test')])
        if args.direct_tail:
            command('tail-build',['cc',*flags,'-pthread','-I'+str(patched/'include'),'-I'+str(patched/'src'),'-I'+str(PROTO),
                *map(str,sorted((patched/'src').glob('*.c'))),str(PROTO/'device.c'),str(PROTO/'tail_tests.c'),'-o',str(out/'tail-test')])
        if args.owner:
            command('owner-C-build',['cc',*flags,'-pthread','-shared','-fPIC','-I'+str(patched/'include'),'-I'+str(patched/'src'),'-I'+str(PROTO),
                *map(str,sorted((patched/'src').glob('*.c'))),str(PROTO/'device.c'),str(PROTO/'owner_bridge.c'),'-o',str(out/'libowner.so')])
            command('owner-Rust-lib',['rustc','+nightly-2025-01-18','--edition=2021','--crate-name','s4_runtime','--crate-type','lib','-Dwarnings',
                str(ROOT/'tests/prototypes/s4_runtime/lib.rs'),'-o',str(out/'libs4_runtime.rlib')])
            command('owner-Rust-build',['rustc','+nightly-2025-01-18','--edition=2021','-Dwarnings',
                str(ROOT/'tests/prototypes/s4_runtime/recovery_bridge_tests.rs'),'--extern','s4_runtime='+str(out/'libs4_runtime.rlib'),
                '-L','native='+str(out),'-l','dylib=owner','-C','link-arg=-Wl,-rpath,'+str(out),'-o',str(out/'owner-test')])
        result['cross_compile']={}
        for arch,triple,extra in [
            ('riscv64','riscv64-unknown-linux-musl',['-march=rv64gc','-mabi=lp64d','-mcmodel=medany']),
            ('loongarch64','loongarch64-unknown-linux-musl',['-mabi=lp64d','-mno-lsx','-mno-lasx']),
        ]:
            cc=ROOT/f'.cache/native/toolchains/{arch}/{triple}/bin/{triple}-gcc'
            for name in ['ext4.c','ext4_fs.c','ext4_ialloc.c','ext4_bcache.c','ext4_balloc.c','ext4_blockdev.c','ext4_super.c']:
                command(arch+'-'+name,[''+str(cc),*flags,*extra,'-ffreestanding','-fno-builtin',
                    '-I'+str(patched/'include'),'-I'+str(patched/'src'),'-I'+str(PROTO),
                    '-c',str(patched/'src'/name),'-o',str(out/f'{arch}-{name}.o')])
            result['cross_compile'][arch]='PASS_COMPILE_ONLY'
        profiles={
            'minimal':'^64bit,^metadata_csum,^has_journal',
            'baseline_features':'none,has_journal,ext_attr,resize_inode,dir_index,filetype,extent,64bit,flex_bg,sparse_super,large_file,huge_file,dir_nlink,extra_isize,metadata_csum',
        }
        result['image_profiles']=profiles
        for profile,features in profiles.items():
            baseimage=out/f'{profile}-fresh.img'
            with baseimage.open('wb') as f:f.truncate(32*1024*1024)
            command(profile+'-mkfs',['mke2fs','-q','-F','-t','ext4','-b','4096','-I','256','-N','1024',
                '-O',features,'-U','12345678-1234-5678-9abc-123456789abc',str(baseimage)])
            for name,kind in [('negative','baseline'),('normal','patched'),('write_error','patched'),('reclaim_error','patched')]:
                label=profile+'-'+name
                image=out/f'{label}.img';shutil.copy2(baseimage,image)
                cmd=[str(out/kind/'test'),str(image)]
                if kind=='patched':cmd.append(name)
                output=command(label,cmd)
                result['cases'][label]={'status':'DIAGNOSTIC_CONFIRMED' if name in ['negative','reclaim_error'] else 'PASS',
                    'log':str((out/f'{label}.log').relative_to(ROOT)),'image':str(image.relative_to(ROOT)),'sha256_after':sha(image)}
                if name=='normal':
                    command(profile+'-offline-fsck',['e2fsck','-fn',str(image)])
                    result['cases'][label]['offline_fsck']='PASS_READ_ONLY'
                if name=='reclaim_error':result.setdefault('blocker_traces',{})[profile]=output
        if args.recovery:
            result['recovery_cases']={}
            for profile in profiles:
                baseimage=out/f'{profile}-fresh.img'
                for case in ['before','repeat','after','inode_after','partial','cancel','budget','admitted','cache_pin','persistent','flush_before','flush_after','verify_read','mount_reuse','unsupported_resize']:
                    label=profile+'-recovery-'+case;image=out/f'{label}.img';shutil.copy2(baseimage,image)
                    output=command(label,[str(out/'recovery-test'),str(image),case])
                    command(label+'-fsck',['e2fsck','-fn',str(image)])
                    image_hash=sha(image)
                    command(label+'-reader',[str(out/'recovery-test'),str(image),'reader'])
                    if sha(image)!=image_hash:raise RuntimeError('readonly content verifier changed image')
                    metrics=re.search(r'record=(\d+) peak=(\d+) pool=(\d+) coordination=(\d+)',output)
                    if not metrics:raise RuntimeError('missing actual resource metrics')
                    result['recovery_cases'][label]={'resource_bytes':{'record':int(metrics[1]),'peak_reservation':int(metrics[2]),'preallocated_record_pool':int(metrics[3]),'coordination_table_sizeof_sum':int(metrics[4])},'status':'PASS_HOST_MINIMAL_SCOPE','log':str((out/f'{label}.log').relative_to(ROOT)),
                        'offline_fsck':'PASS_READ_ONLY','fresh_process_content':'PASS_READ_ONLY','image':str(image.relative_to(ROOT)),
                        'sha256_after':image_hash,'trace':output}
            result['recovery_status']='PASS_MINIMAL_HOST_PROTOTYPE_ONLY'
        if args.direct_tail:
            result['tail_cases']={}
            for profile in profiles:
                for case in ['before','after','partial','repeat','persistent','cancel','budget','cache_pin','admitted','between','prepare_read','second_batch','limit']:
                    label=profile+'-tail-'+case;image=out/f'{label}.img';shutil.copy2(out/f'{profile}-fresh.img',image)
                    output=command(label,[str(out/'tail-test'),str(image),case])
                    command(label+'-fsck',['e2fsck','-fn',str(image)])
                    image_hash=sha(image);command(label+'-reader',[str(out/'tail-test'),str(image),'reader'])
                    if sha(image)!=image_hash:raise RuntimeError('tail readonly verifier changed image')
                    result['tail_cases'][label]={'status':'PASS_HOST_DIRECT_TAIL_ONLY','log':str((out/f'{label}.log').relative_to(ROOT)),
                        'offline_fsck':'PASS_READ_ONLY','fresh_process_content':'PASS_READ_ONLY','sha256_after':image_hash,'trace':output}
            result['tail_status']='PASS_BOUNDED_DIRECT_TAIL_HOST_ONLY'
        if args.owner:
            result['owner_cases']={}
            for profile in profiles:
                for scenario in range(5):
                    label=profile+'-owner-'+str(scenario);image=out/f'{label}.img';shutil.copy2(out/f'{profile}-fresh.img',image)
                    output=command(label,[str(out/'owner-test'),str(image),str(scenario)])
                    command(label+'-fsck',['e2fsck','-fn',str(image)]);image_hash=sha(image)
                    command(label+'-reader',[str(out/'tail-test'),str(image),'reader'])
                    if sha(image)!=image_hash:raise RuntimeError('owner readonly verifier changed image')
                    result['owner_cases'][label]={'status':'PASS_REAL_C_RUST_HOST_ONLY','trace':output,'offline_fsck':'PASS_READ_ONLY',
                        'fresh_process_content':'PASS_READ_ONLY','log':str((out/f'{label}.log').relative_to(ROOT)),'sha256_after':image_hash}
            result['owner_status']='PASS_REAL_C_RUST_RESERVED_OWNER_HOST_ONLY'
        result['status']='PARTIAL'
        result['blocker']='Full nonempty/extent/xattr reclaim, C/Rust integration and real kernel gates remain unverified.' if args.recovery else 'Legacy quarantine-only negative control still exposes inconsistent counters; use --recovery for accepted minimal prototype.'
    except Exception as exc:
        result['status']='FAIL';result['failure']=f'{type(exc).__name__}: {exc}'
    result['production_unchanged']=before=={n:sha(ROOT/n) for n in tracked}
    if not result['production_unchanged']:result['status']='FAIL'
    result['elapsed_seconds']=time.monotonic()-started
    (out/'result.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(f"{result.get('owner_status',result.get('tail_status',result.get('recovery_status',result['status']))) if result['status']!='FAIL' else 'FAIL'}; backend={result['status']}: {out.relative_to(ROOT)}")
    return 0 if result.get('recovery_status')=='PASS_MINIMAL_HOST_PROTOTYPE_ONLY' and result['status']=='PARTIAL' else (0 if result['status']=='PASS' else 1)


if __name__=='__main__':raise SystemExit(main())
