"""Install only the accepted A bounded block prototype in a private export."""
from pathlib import Path
import difflib,shutil,re

def apply(sandbox,proto,patch):
    sandbox,proto=Path(sandbox),Path(proto);originals={}
    def edit(name,old,new,count=1):
        p=sandbox/name;s=p.read_text();originals.setdefault(name,s)
        if s.count(old)!=count:raise RuntimeError(f'{name}: anchor count {s.count(old)} != {count}: {old[:60]}')
        p.write_text(s.replace(old,new))
    types='crate::s4_block_pool'
    methods='''
    fn bounded_read(&self, _id:usize, _buf:&mut [u8])->Result<(),crate::syscall::SysError>{Err(crate::syscall::SysError::EOPNOTSUPP)}
    fn bounded_write(&self, _id:usize, _buf:&[u8])->Result<(),crate::syscall::SysError>{Err(crate::syscall::SysError::EOPNOTSUPP)}
'''
    sigs=[('reserve','class:'+types+'::Class',types+'::Ticket'),
          ('submit','t:'+types+'::Ticket,op:'+types+'::Op,sector:usize,write:&[u8],len:usize','()'),
          ('poll','','bool'),('finish','t:'+types+'::Ticket,out:&mut [u8]','()'),
          ('cancel','t:'+types+'::Ticket','()'),('pending','t:'+types+'::Ticket','bool')]
    for name,args,ret in sigs:
        methods+=f'    fn s4_{name}(&self,{args})->Result<{ret},crate::syscall::SysError>{{Err(crate::syscall::SysError::EOPNOTSUPP)}}\n'
    methods+='    fn s4_info(&self)->[usize;8]{[0;8]}\n'
    edit('os/src/devices/mod.rs','    /// Read data form block to buffer',methods+'    /// Read data form block to buffer')
    for kind,transport in [('mmio','MmioTransport'),('pci','PciTransport')]:
        name=f'os/src/drivers/block/{kind}_blk.rs';p=sandbox/name;s=p.read_text();originals[name]=s
        s=s.replace('use virtio_drivers::device::blk::VirtIOBlk;','use crate::s4_block_pool::{Driver as VirtIOBlk,Class,Op};')
        s=s.replace(f'VirtIOBlk<VirtioHal, {transport}>',f'VirtIOBlk<{transport}>').replace(f'VirtIOBlk::<VirtioHal, {transport}>',f'VirtIOBlk::<{transport}>')
        a=s.index('impl BlockDevice for ');b=s.index('\nimpl Device for ',a)
        cls='VirtIOMMIOBlock' if kind=='mmio' else 'VirtIOPCIBlock'
        block=f'''impl BlockDevice for {cls} {{
    fn size(&self)->u64{{self.blk.exclusive_access().capacity()*512}}
    fn block_size(&self)->usize{{512}}
    fn buffer_cache(&self)->Option<Arc<BufferCache>>{{None}}
    fn flush(&self)->Result<(),crate::syscall::SysError>{{self.blk.exclusive_access().sync(Class::Ordinary,Op::Flush,0,&mut [],&[])}}
    fn bounded_read(&self,id:usize,buf:&mut [u8])->Result<(),crate::syscall::SysError>{{
        if buf.len()%512!=0||buf.is_empty(){{return Err(crate::syscall::SysError::EINVAL);}}
        for (i,part) in buf.chunks_mut(4096).enumerate(){{self.blk.exclusive_access().sync(Class::Ordinary,Op::Read,id+i*8,part,&[])?;}}Ok(())
    }}
    fn bounded_write(&self,id:usize,buf:&[u8])->Result<(),crate::syscall::SysError>{{
        if buf.len()%512!=0||buf.is_empty(){{return Err(crate::syscall::SysError::EINVAL);}}
        for (i,part) in buf.chunks(4096).enumerate(){{self.blk.exclusive_access().sync(Class::Ordinary,Op::Write,id+i*8,&mut [],part)?;}}Ok(())
    }}
    fn direct_read_block(&self,id:usize,buf:&mut [u8]){{self.bounded_read(id,buf).expect("ordinary bounded read failed");}}
    fn direct_write_block(&self,id:usize,buf:&[u8]){{self.bounded_write(id,buf).expect("ordinary bounded write failed");}}
'''
        argnames={'reserve':'class','submit':'t,op,sector,write,len','poll':'','finish':'t,out','cancel':'t','pending':'t'}
        for fn,args,ret in sigs:
            block+=f'    fn s4_{fn}(&self,{args})->Result<{ret},crate::syscall::SysError>{{self.blk.exclusive_access().{fn}({argnames[fn]})}}\n'
        block+='    fn s4_info(&self)->[usize;8]{let b=self.blk.exclusive_access();[b.allocated_bytes(),b.submitted,b.completed,b.cancelled_completed,b.cancelled_errors,b.first_error.map(|e|e as usize).unwrap_or(0),b.driver_bytes(),b.flush_supported() as usize]}\n}\n'
        s=s[:a]+block+s[b:];p.write_text(s)
    name='os/src/fs/ext4/disk.rs'
    p=sandbox/name;s=p.read_text();originals[name]=s
    for method,count in [('read',3),('write',2)]:
        s,n=re.subn(r'self\.dev\.'+method+r'_block\(([^;]+)\);',r'self.dev.bounded_'+method+r'(\1).map_err(|e| e as i32)?;',s);assert n==count
    s=s.replace('fn flush(_dev: &mut Self::DevType) -> Result<usize, i32> {\n        Ok(0)','fn flush(dev: &mut Self::DevType) -> Result<usize, i32> {\n        dev.dev.flush().map(|()|0).map_err(|e|e as i32)')
    p.write_text(s);edit('os/src/fs/ext4/mod.rs','mod disk;','pub(crate) mod disk;')
    name='third_party/lwext4_rust/src/blockdev.rs'
    for method in ['read','write']:
        edit(name,f'        match {method}_cnt {{\n            Ok(v) => v,\n            Err(_e) => return EIO as _,\n        }};',f'        match {method}_cnt {{\n            Ok(v) if v == buf_len => (),\n            _ => return EIO as _,\n        }};')
    edit('os/src/mm/allocator/heap_allocator.rs','    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {','    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {\n        if crate::s4_pool_probe::deny_heap(){return core::ptr::null_mut();}')
    edit('os/src/mm/allocator/heap_allocator.rs','    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, alloc::alloc::AllocError> {','    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, alloc::alloc::AllocError> {\n        if crate::s4_pool_probe::deny_heap(){return Err(alloc::alloc::AllocError);}')
    edit('os/src/mm/allocator/frame_allocator.rs','    fn alloc_with_align(&self, cnt: usize, align_log2: usize) -> Option<Range<PhysPageNum>> {','    fn alloc_with_align(&self, cnt: usize, align_log2: usize) -> Option<Range<PhysPageNum>> {\n        if crate::s4_pool_probe::deny_frames(){return None;}')
    edit('os/src/main.rs','mod executor;','mod executor;\nmod s4_block_pool;\nmod s4_pool_probe;')
    edit('os/src/main.rs','        executor::init();','        executor::init();\n        s4_pool_probe::run();')
    edit('os/src/executor/mod.rs','    let mut len = 0;','    let mut len = 0;\n    crate::s4_pool_probe::background();')
    edit('os/src/executor/mod.rs','        runnable.run();','        runnable.run();\n        crate::s4_pool_probe::background();',2)
    for src,dst in [('block_pool.rs','os/src/s4_block_pool.rs'),('kernel_probe.rs','os/src/s4_pool_probe.rs')]:
        originals[dst]='';shutil.copy2(proto/src,sandbox/dst)
    changes=[]
    for name,old in originals.items():
        for line in difflib.unified_diff(old.splitlines(True),(sandbox/name).read_text().splitlines(True),fromfile='a/'+name if old else '/dev/null',tofile='b/'+name):
            changes.append(line if line.endswith('\n') else line+'\n\\ No newline at end of file\n')
    patch.write_text(''.join(changes))
