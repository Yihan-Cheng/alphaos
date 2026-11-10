"""Authorized private S4 fixes; never edits the production checkout."""
from pathlib import Path
import importlib.util,shutil,difflib

def apply(root,proto,patch):
 root,proto=Path(root),Path(proto)
 old={str(p.relative_to(root)):p.read_bytes() for base in ['os','hal','third_party'] for p in (root/base).rglob('*') if p.is_file()}
 def edit(n,a,b):
  p=root/n;s=p.read_text();assert s.count(a)==1,(n,a[:60],s.count(a));p.write_text(s.replace(a,b))
 spec=importlib.util.spec_from_file_location('pool',proto.parent/'s4_device_pool/apply_overlay.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);m.apply(root,proto.parent/'s4_device_pool',patch.with_name('pool.patch'))
 edit('os/src/main.rs','        s4_pool_probe::run();','')
 (root/'os/src/s4_pool_probe.rs').write_text('pub fn deny_heap()->bool{false}\npub fn deny_frames()->bool{false}\npub fn shared(){}\npub fn background(){}\n')
 # A transport is created once, and moved to exactly one selected driver.
 n='os/src/devices/manager.rs';p=root/n;s=p.read_text();a=s.index('        for deivce in mmio.enumerate_devices()');b=s.index('        self.mmio = Some(mmio);',a)
 s=s[:a]+'''        for device in mmio.enumerate_devices() {
            if let Ok(transport) = device.transport() {
                let kind = transport.device_type();
                hal::println!("S4_MMIO_CLASSIFY base={:#x} kind={:?}",device.mmio_region.start,kind);
                match kind {
                    virtio_drivers::transport::DeviceType::Block => {
                        let dev = Arc::new(VirtIOMMIOBlock::new(device.clone(), transport));
                        if let Some(irq) = dev.irq_no() { self.irq_map.insert(irq,dev.clone()); }
                        self.devices.insert(dev.dev_id(),dev);
                    }
                    virtio_drivers::transport::DeviceType::Network if self.net_transport.is_none() => {
                        self.net_transport = Some(transport);
                    }
                    _ => {
                        // No driver has owned/initialized this device. Deliberately reset it
                        // by dropping its sole transport; never revisit an initialized device.
                        hal::println!("S4_MMIO_UNSUPPORTED_RESET kind={:?}",kind);
                        drop(transport);
                    }
                }
            }
        }
'''+s[b:]
 s=s.replace('    pub net_meta: Option<DeviceMeta>,','    pub net_meta: Option<DeviceMeta>,\n    net_transport: Option<MmioTransport>,\n    net_driver: Option<alloc::boxed::Box<VirtIoNetDevImpl>>,')
 s=s.replace('            net_meta: None,','            net_meta: None,\n            net_transport: None,\n            net_driver: None,')
 a=s.index('    pub fn init_net(');b=s.index('    // get the current irq',a)
 s=s[:a]+'''    pub fn init_net(&mut self) {
        if let Some(transport) = self.net_transport.take() {
            self.net_driver = Some(VirtIoNetDevImpl::new(transport).expect("net init"));
        }
        // Existing networking policy remains loopback. Keep discovered driver alive.
        init_network(LoopbackDevice::new(),false);
    }

'''+s[b:];p.write_text(s)
 spec=importlib.util.spec_from_file_location('backend',proto.parent/'s4_backend/apply_overlay.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m);m.apply(root/'third_party/lwext4_rust/c/lwext4',proto.parent/'s4_backend',patch.with_name('backend.patch'))
 edit('third_party/lwext4_rust/build.rs','-std=gnu99 -fPIC','-DCONFIG_USE_DEFAULT_CFG=1 -DCONFIG_HAVE_OWN_ERRNO=0 -DCONFIG_BLOCK_DEV_CACHE_SIZE=16 -DCONFIG_DEBUG_ASSERT=0 -DCONFIG_DEBUG_PRINTF=0 -std=gnu99 -fPIC')
 edit('third_party/lwext4_rust/c/ulibc.c','#include <string.h>','#include <string.h>\n#include <stdio.h>')
 edit('third_party/lwext4_rust/build.rs','.arg("-DCMAKE_BUILD_TYPE=Release")','.arg("-DLIB_ONLY=ON").arg("-DCMAKE_BUILD_TYPE=Release")')
 # Separate reusable writeout from unmount's state/cleanup transitions.
 edit('third_party/lwext4_rust/c/lwext4/src/ext4_fs.c','int ext4_fs_fini(struct ext4_fs *fs)','int alpha_fs_commit(struct ext4_fs *fs)\n{\n if (fs->read_only) return EOK;\n return ext4_sb_write(fs->bdev, &fs->sb);\n}\n\nint ext4_fs_fini(struct ext4_fs *fs)')
 edit('third_party/lwext4_rust/c/lwext4/src/ext4_fs.c','return ext4_sb_write(fs->bdev, &fs->sb);\n\n\treturn EOK;','return alpha_fs_commit(fs);\n\n\treturn EOK;')
 p=root/'third_party/lwext4_rust/c/lwext4/src/ext4.c';p.write_text(p.read_text()+'\n'+(proto/'mount_commit.inc').read_text())
 edit('os/src/fs/vfs/superblock.rs','    /// get the inner data of superblock','    fn commit_metadata(&self, _test:usize)->Result<(),crate::syscall::SysError>{Err(crate::syscall::SysError::EOPNOTSUPP)}\n    /// get the inner data of superblock')
 edit('os/src/fs/ext4/superblock.rs','    block: Ext4BlockWrapper<Disk>,','    block: Ext4BlockWrapper<Disk>,\n    mount: alloc::ffi::CString,\n    committing: core::sync::atomic::AtomicBool,\n    pending: core::sync::atomic::AtomicBool,')
 edit('os/src/fs/ext4/superblock.rs','Arc::new(Self {inner, block})','Arc::new(Self {inner, block, mount: alloc::ffi::CString::new(mount_point).unwrap(), committing: core::sync::atomic::AtomicBool::new(false), pending: core::sync::atomic::AtomicBool::new(true)})')
 edit('os/src/fs/ext4/superblock.rs','    fn inner(&self)',(proto/'mount_method.rs').read_text()+'\n    fn inner(&self)')
 n='os/src/fs/ext4/inode.rs';p=root/n;s=p.read_text();a=s.index('        self.file.lock().file_cache_flush()');b=s.index('\n    }',a)
 s=s[:a]+'''        let test = { let f=self.file.lock();let p=f.get_path();let p=p.to_str().unwrap();
            if p.ends_with("s4-submit") {1} else if p.ends_with("s4-barrier") {2} else {0} };
        let sb = self.inner.super_block.as_ref().and_then(|s|s.upgrade()).ok_or(SysError::EIO)?;
        sb.commit_metadata(test)
'''+s[b:];p.write_text(s)
 # Shared state for this fixed-file adapter. Existing generic paths remain baseline.
 edit('os/src/main.rs','mod executor;','mod executor;\nmod s4_file_state;')
 shutil.copy2(proto/'file_state.rs',root/'os/src/s4_file_state.rs')
 edit('os/src/fs/page/page.rs','    pub is_dirty: AtomicBool,','    pub is_dirty: AtomicBool,\n    pub s4_generation: AtomicUsize,\n    pub s4_written: AtomicUsize,\n    pub s4_closed: AtomicBool,')
 edit('os/src/fs/page/page.rs','            index,','            s4_generation: AtomicUsize::new(0),\n            s4_written: AtomicUsize::new(0),\n            s4_closed: AtomicBool::new(false),\n            index,')
 edit('os/src/fs/page/page.rs','        self.is_dirty.store(true, Ordering::Release);','        assert!(!self.s4_closed.load(Ordering::SeqCst));\n        let generation=self.s4_generation.fetch_add(1,Ordering::SeqCst)+1;\n        hal::println!("S4_PAGE_NOTICE page={} generation={}",self.ppn().0,generation);\n        self.is_dirty.store(true, Ordering::Release);')
 edit('os/src/fs/ext4/inode.rs','    cache: Arc<PageCache>,','    cache: Arc<PageCache>,\n    s4_state: Option<Arc<crate::s4_file_state::FileState>>,')
 edit('os/src/fs/ext4/inode.rs','        Self {\n            inner:', '        let s4_state=if path.ends_with("/s4-page"){Some(crate::s4_file_state::FileState::open(path).expect("fixed prototype session"))}else{None};\n        let cache=s4_state.as_ref().map(|s|s.cache.clone()).unwrap_or_else(||Arc::new(PageCache::new()));\n        Self {\n            inner:')
 edit('os/src/fs/ext4/inode.rs','            cache: Arc::new(PageCache::new()),','            cache, s4_state,')
 edit('os/src/fs/ext4/inode.rs','        let cache = self.cache.clone();\n        {','        if let Some(state)=self.s4_state.as_ref(){\n            state.sync(self)?;\n            let sb=self.inner.super_block.as_ref().and_then(|s|s.upgrade()).ok_or(SysError::EIO)?;\n            sb.commit_metadata(0)?;\n            state.acknowledge()?;\n            return Ok(());\n        }\n        let cache = self.cache.clone();\n        {')
 edit('os/src/fs/ext4/inode.rs','        debug!("To read_at {}, buf len={}", offset, buf.len());','        if let Some(s)=self.s4_state.as_ref(){return s.read(offset,buf); }\n        debug!("To read_at {}, buf len={}", offset, buf.len());')
 edit('os/src/fs/ext4/inode.rs','        debug!("To write_at {}, buf len={}", offset, buf.len());','        if let Some(s)=self.s4_state.as_ref(){return s.write(offset,buf); }\n        debug!("To write_at {}, buf len={}", offset, buf.len());')
 # Physical-frame scan is explicitly limited to the current owning VM, not a claim of full rmap.
 edit('os/src/mm/vm/uvm.rs','    pub fn new() -> Self {','''    pub fn s4_reprotect(&mut self,ppn:PhysPageNum)->usize {
        let mut count=0;
        for area in self.areas.iter().map(|(_,area)|area) {
            if !area.map_flags.contains(MapFlags::SHARED){continue;}
            for (&vpn,frame) in area.frames.iter(){
                if frame.range_ppn.start!=ppn{continue;}
                if let Some((pte,_))=self.page_table.find_pte(vpn){
                    pte.set_writable(false);pte.set_dirty(false);
                    unsafe{Instruction::tlb_flush_addr(vpn.start_addr().0);}
                    count+=1;
                }
            }
        }
        count
    }
    pub fn new() -> Self {''')
 edit('os/src/mm/vm/uvm.rs','                if self.map_flags.contains(MapFlags::SHARED) {\n                    pte.set_writable(true);','''                if self.map_flags.contains(MapFlags::SHARED) {
                    if let UserVmFile::File(ref file)=self.file {
                        let offset=self.offset+(vpn.0-self.range_vpn().start.0)*4096;
                        let inode=file.inode().map_err(|_|())?;
                        if let Some(page)=inode.cache().and_then(|c|c.get_page(offset)) {
                            if page.s4_closed.load(core::sync::atomic::Ordering::SeqCst){return Err(());}
                            page.set_dirty();
                        }
                    }
                    pte.set_writable(true);''')
 # Initial shared installation is read-only unless a write notice precedes granting W.
 n='os/src/mm/vm/uvm.rs';p=root/n;t=p.read_text();start=t.index('    fn map_shared_file(');end=t.index('    fn map_shared_memory(',start);part=t[start:end]
 part=part.replace('        let pte = page_table','        let mut initial_perm=perm; initial_perm.remove(MapPerm::W);\n        if access_type.contains(PageFaultAccessType::WRITE){page.set_dirty();initial_perm=perm;}\n        let pte = page_table').replace('.map(vpn, page.ppn(), perm, PageLevel::Small)','.map(vpn, page.ppn(), initial_perm, PageLevel::Small)').replace('            page.set_dirty();','')
 t=t[:start]+part+t[end:];p.write_text(t)
 lines=[]
 for base in ['os','hal','third_party']:
  for p in sorted((root/base).rglob('*')):
   if not p.is_file():continue
   n=str(p.relative_to(root));before=old.get(n,b'');after=p.read_bytes()
   if before!=after:
    lines.extend(difflib.unified_diff(before.decode().splitlines(True),after.decode().splitlines(True),fromfile='a/'+n if before else '/dev/null',tofile='b/'+n))
 patch.write_text(''.join(lines))
