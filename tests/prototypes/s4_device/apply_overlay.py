"""Private device boundary/resource audit; no production changes or recovery admission."""
from pathlib import Path
import difflib
import shutil

def apply(sandbox, proto, patch):
    sandbox,proto=Path(sandbox),Path(proto)
    originals={}
    def edit(name,old,new,count=1):
        p=sandbox/name;s=p.read_text();originals.setdefault(name,s)
        if s.count(old)!=count:raise RuntimeError(f'{name}: expected {count} anchors: {old[:70]}')
        p.write_text(s.replace(old,new))
    name='os/src/devices/mod.rs'
    edit(name,'    /// Read data form block to buffer', '''    // Recovery-specific fallible path. Unreviewed drivers do not opt in.
    fn recovery_read(&self, _id: usize, _buf: &mut [u8]) -> Result<(), crate::syscall::SysError> {
        Err(crate::syscall::SysError::EOPNOTSUPP)
    }
    fn recovery_write(&self, _id: usize, _buf: &[u8]) -> Result<(), crate::syscall::SysError> {
        Err(crate::syscall::SysError::EOPNOTSUPP)
    }
    /// Read data form block to buffer''')
    for transport in ['mmio','pci']:
        name=f'os/src/drivers/block/{transport}_blk.rs'
        edit(name,'    fn direct_read_block(','''    fn recovery_read(&self, id: usize, buf: &mut [u8]) -> Result<(), crate::syscall::SysError> {
        self.blk.exclusive_access().read_blocks(id, buf).map_err(|_| crate::syscall::SysError::EIO)
    }
    fn recovery_write(&self, id: usize, buf: &[u8]) -> Result<(), crate::syscall::SysError> {
        self.blk.exclusive_access().write_blocks(id, buf).map_err(|_| crate::syscall::SysError::EIO)
    }
    fn direct_read_block(''')
        edit(name,'    buffer_cache: Arc<BufferCache>','    flush_capable: bool,\n    buffer_cache: Arc<BufferCache>')
        edit(name,'        self.blk.exclusive_access().flush().map_err', '        if !self.flush_capable { return Err(crate::syscall::SysError::EOPNOTSUPP); }\n        self.blk.exclusive_access().flush().map_err')
        edit(name,'Self { blk, meta, buffer_cache }','Self { blk, meta, buffer_cache, flush_capable }')
        if transport=='mmio':
            edit(name,'mmio_transport: MmioTransport) -> Self {','mut mmio_transport: MmioTransport) -> Self {\n        let flush_capable = mmio_transport.read_device_features() & (1 << 9) != 0;')
        else:
            edit(name,'        let blk = UPSafeCell::new(','        let mut transport = pci_dev.transport.unwrap();\n        let flush_capable = transport.read_device_features() & (1 << 9) != 0;\n        let blk = UPSafeCell::new(')
            edit(name,'new(pci_dev.transport.unwrap())','new(transport)')
    name='os/src/fs/ext4/disk.rs'
    for method in ['read','write']:
        old=f'self.dev.{method}_block('
        # Five call sites total, all in Disk's existing per-sector path.
        p=sandbox/name;s=p.read_text();originals.setdefault(name,s)
        import re
        s,n=re.subn(r'self\.dev\.'+method+r'_block\(([^;]+)\);',r'self.dev.recovery_'+method+r'(\1).map_err(|e| e as i32)?;',s)
        assert n==(3 if method=='read' else 2)
        p.write_text(s)
    edit(name,'fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {\n        Ok(0)','fn flush(dev: &mut Self::DevType) -> Result<usize, i32> {\n        dev.dev.flush().map(|()| 0).map_err(|e| e as i32)')
    edit('os/src/fs/ext4/mod.rs','mod disk;','pub(crate) mod disk;')
    # Never treat a successful short callback as a complete C block transfer.
    name='third_party/lwext4_rust/src/blockdev.rs'
    for method in ['read','write']:
        edit(name,f'''        match {method}_cnt {{
            Ok(v) => v,
            Err(_e) => return EIO as _,
        }};''',f'''        match {method}_cnt {{
            Ok(v) if v == buf_len => (),
            _ => return EIO as _,
        }};''')
    for arch,pages in [('riscv64','cnt'),('loongarch64','pages')]:
        name=f'os/src/drivers/dma/{arch}.rs'
        edit(name,f'        let frames = frames_alloc({pages}).unwrap();',f'        crate::s4_device::share({pages});\n        let frames = frames_alloc({pages}).unwrap();')
        edit(name,'        frames_dealloc(range_ppn);','        crate::s4_device::unshare((buffer.len() + Constant::PAGE_SIZE - 1) / Constant::PAGE_SIZE);\n        frames_dealloc(range_ppn);')
    edit('os/src/mm/allocator/heap_allocator.rs','        HEAP_INSTANCE\n            .lock()','        crate::s4_device::allocation();\n        HEAP_INSTANCE\n            .lock()',2)
    edit('os/src/main.rs','mod executor;','mod executor;\nmod s4_device;')
    edit('os/src/main.rs','        executor::init();','        executor::init();\n        s4_device::run();')
    new='os/src/s4_device.rs';originals[new]='';shutil.copy2(proto/'kernel_probe.rs',sandbox/new)
    changes=[]
    for name,old in originals.items():
        for line in difflib.unified_diff(old.splitlines(True),(sandbox/name).read_text().splitlines(True),fromfile='a/'+name if old else '/dev/null',tofile='b/'+name):
            changes.append(line if line.endswith('\n') else line+'\n\\ No newline at end of file\n')
    patch.write_text(''.join(changes))
