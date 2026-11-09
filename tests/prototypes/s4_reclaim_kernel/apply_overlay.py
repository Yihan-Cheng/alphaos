"""Compose accepted private backend+device changes and the narrow kernel reclaim bridge."""
from pathlib import Path
import difflib,importlib.util,shutil,re

def apply(sandbox,proto,patch):
    sandbox,proto=Path(sandbox),Path(proto)
    names=['os/src/devices/mod.rs','os/src/drivers/block/mmio_blk.rs','os/src/drivers/block/pci_blk.rs','os/src/fs/ext4/disk.rs','os/src/fs/ext4/mod.rs','os/src/fs/mod.rs','os/src/main.rs','os/src/executor/mod.rs','os/src/mm/allocator/heap_allocator.rs','os/src/mm/allocator/frame_allocator.rs','third_party/lwext4_rust/src/blockdev.rs','third_party/lwext4_rust/build.rs','third_party/lwext4_rust/c/ulibc.c']
    native=sandbox/'third_party/lwext4_rust/c/lwext4'
    names += [str(p.relative_to(sandbox))for p in(native/'src').glob('*.c')]+[str(native.relative_to(sandbox))+'/include/ext4_types.h']
    old={n:(sandbox/n).read_text() for n in names}
    def module(path,key):
        spec=importlib.util.spec_from_file_location(key,path);m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);return m
    module(proto.parent/'s4_device_pool/apply_overlay.py','pool_overlay').apply(sandbox,proto.parent/'s4_device_pool',patch.with_name('device.patch'))
    module(proto.parent/'s4_backend/apply_overlay.py','backend_overlay').apply(native,proto.parent/'s4_backend',patch.with_name('backend.patch'))
    def edit(name,a,b):
        p=sandbox/name;s=p.read_text()
        if s.count(a)!=1:raise RuntimeError(f'{name} anchor {a[:50]} count {s.count(a)}')
        p.write_text(s.replace(a,b))
    # Native prototype cache budget matches the previously proved 16-entry backend.
    edit('third_party/lwext4_rust/build.rs','-std=gnu99 -fPIC','-DCONFIG_USE_DEFAULT_CFG=1 -DCONFIG_HAVE_OWN_ERRNO=0 -DCONFIG_BLOCK_DEV_CACHE_SIZE=16 -DCONFIG_DEBUG_ASSERT=0 -DCONFIG_DEBUG_PRINTF=0 -std=gnu99 -fPIC')
    edit('third_party/lwext4_rust/c/ulibc.c','#include <string.h>','#include <string.h>\n#include <stdio.h>')
    edit('third_party/lwext4_rust/build.rs','.arg("-DCMAKE_BUILD_TYPE=Release")','.arg("-DLIB_ONLY=ON").arg("-DCMAKE_BUILD_TYPE=Release")')
    # A terminal self-test before VFS initialization: two-device profile, normal
    # test unmount then orderly guest shutdown. Full userspace startup is not this batch.
    edit('os/src/main.rs','        s4_pool_probe::run();','')
    edit('os/src/main.rs','        devices::init();','        devices::init();\n        s4_pool_probe::run();')
    name='os/src/fs/ext4/disk.rs'
    edit(name,'    dev: Arc<dyn BlockDevice>,','    dev: Arc<dyn BlockDevice>,\n    recovery:Option<crate::s4_block_pool::Ticket>,')
    edit(name,'            dev,','            dev,\n            recovery:None,')
    edit(name,'impl Disk {','impl Disk {\n'+(proto/'disk_methods.rs').read_text())
    s=(sandbox/name).read_text()
    s=re.sub(r'self\.dev\.bounded_(read|write)\(([^;]+)\)\.map_err\(\|e\| e as i32\)\?;',r'self.backend_\1(\2)?;',s)
    (sandbox/name).write_text(s)
    for name,dst in [('kernel_probe.rs','os/src/s4_pool_probe.rs')]:shutil.copy2(proto/name,sandbox/dst)
    # Record C allocation sites while preserving original allocator semantics.
    header=native/'include/ext4_types.h'
    with header.open('a') as f:f.write('''
#undef ext4_malloc
#undef ext4_calloc
#undef ext4_realloc
void *alpha_trace_malloc(size_t,const char*,unsigned);
void *alpha_trace_calloc(size_t,size_t,const char*,unsigned);
void *alpha_trace_realloc(void*,size_t,const char*,unsigned);
#define ext4_malloc(n) alpha_trace_malloc((n),__FILE__,__LINE__)
#define ext4_calloc(m,n) alpha_trace_calloc((m),(n),__FILE__,__LINE__)
#define ext4_realloc(p,n) alpha_trace_realloc((p),(n),__FILE__,__LINE__)
''')
    # Diagnostic only: distinguish I/O failure from C mount-slot reuse after normal teardown.
    with (native/'src/session.h').open('a') as f:f.write('\nvoid alpha_kernel_mount_trace(unsigned,int,struct ext4_blockdev*);\n')
    for file,anchor,tag in [('src/ext4.c','r = ext4_block_init(bd);',1),('src/ext4.c','r = ext4_fs_init(&mp->fs, bd, read_only);',2),('src/ext4_fs.c','r = ext4_sb_read(fs->bdev, &fs->sb);',10),('src/ext4_fs.c','r = ext4_sb_write(fs->bdev, &fs->sb);',11)]:
        p=native/file;t=p.read_text();assert t.count(anchor)==1
        arg='bd' if file.endswith('ext4.c') else 'fs->bdev'
        p.write_text(t.replace(anchor,anchor+f' alpha_kernel_mount_trace({tag},r,{arg});'))
    # Hook at the last pre-mutation boundary and after verified successful completion.
    path=native/'src/alpha_recovery.inc';s=path.read_text();s='extern int alpha_kernel_reserve(struct ext4_blockdev*);\nextern void alpha_kernel_begin(void);\nextern void alpha_kernel_retire(struct ext4_blockdev*);\n'+s
    s=s.replace('    /* All identity, buffers, absolute targets and isolation ownership exist before mutation. */','''    e=alpha_kernel_reserve(bd);
    if(e){alpha_recovery_drop_clean_pins(r,bd);r->active=false;m->recovery_phase=ALPHA_NORMAL;return e;}
    alpha_kernel_begin();
    /* All identity, buffers, absolute targets and isolation ownership exist before mutation. */''')
    s=s.replace("    /* Mount's error/sequence remain observable after successful recovery. */","    alpha_kernel_retire(bd);\n    /* Mount's error/sequence remain observable after successful recovery. */")
    path.write_text(s);shutil.copy2(proto/'bridge.inc',native/'src/alpha_kernel_bridge.inc')
    with (native/'src/ext4.c').open('a') as f:f.write('\n#include "alpha_kernel_bridge.inc"\n')
    # Host-only diagnostic hook is not used; provide a definition for its unresolved symbol.
    with (native/'src/ext4.c').open('a') as f:f.write('\nvoid alpha_arm_next_device_write(void) {}\n')
    for n in ['os/src/s4_block_pool.rs','os/src/s4_pool_probe.rs']+ [str(p.relative_to(sandbox)) for p in (native/'src').glob('alpha_*')]+[str(native.relative_to(sandbox))+'/src/session.h']:
        old.setdefault(n,'')
    lines=[]
    for n,a in old.items():
        for line in difflib.unified_diff(a.splitlines(True),(sandbox/n).read_text().splitlines(True),fromfile='a/'+n if a else '/dev/null',tofile='b/'+n):lines.append(line if line.endswith('\n')else line+'\n\\ No newline at end of file\n')
    patch.write_text(''.join(lines))
