"""Private-only diagnostic instrumentation. Does not repair the observed behavior."""
from pathlib import Path
import importlib.util,shutil,difflib

def apply(sandbox,proto,profile,patch):
 sandbox,proto=Path(sandbox),Path(proto);old={}
 def edit(name,a,b,count=1):
  p=sandbox/name;s=p.read_text();old.setdefault(name,s);assert s.count(a)==count,(name,a[:50],s.count(a));p.write_text(s.replace(a,b))
 if profile=='pool':
  spec=importlib.util.spec_from_file_location('pool',proto.parent/'s4_device_pool/apply_overlay.py');m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)
  # Record before composition for one reviewable baseline-to-final patch.
  for n in ['os/src/devices/mod.rs','os/src/drivers/block/mmio_blk.rs','os/src/drivers/block/pci_blk.rs','os/src/fs/ext4/disk.rs','os/src/fs/ext4/mod.rs','third_party/lwext4_rust/src/blockdev.rs','os/src/mm/allocator/heap_allocator.rs','os/src/mm/allocator/frame_allocator.rs','os/src/main.rs','os/src/executor/mod.rs']:old[n]=(sandbox/n).read_text()
  m.apply(sandbox,proto.parent/'s4_device_pool',patch.with_name('device.patch'))
  edit('os/src/main.rs','        s4_pool_probe::run();','')
 else:edit('os/src/main.rs','mod executor;','mod executor;\nmod s4_pool_probe;')
 edit('os/src/main.rs','        devices::init();','        devices::init();\n        s4_pool_probe::run();')
 edit('os/src/devices/mod.rs','    /// Read data form block to buffer','    fn diag_read(&self,id:usize,buf:&mut [u8])->Result<(),crate::syscall::SysError>;\n    /// Read data form block to buffer')
 for kind in ['mmio','pci']:
  n=f'os/src/drivers/block/{kind}_blk.rs'
  body='self.bounded_read(id,buf)' if profile=='pool' else 'self.blk.exclusive_access().read_blocks(id,buf).map_err(|e|{hal::println!("S4_DIAG_VENDOR_READ_ERROR error={:?}",e);crate::syscall::SysError::EIO})'
  edit(n,'    fn size(&self)',f'    fn diag_read(&self,id:usize,buf:&mut [u8])->Result<(),crate::syscall::SysError>{{{body}}}\n    fn size(&self)')
 # Other implementors use ordinary wrapper. Both actual VirtIO drivers override with real results.
 edit('os/src/devices/mod.rs','fn diag_read(&self,id:usize,buf:&mut [u8])->Result<(),crate::syscall::SysError>;','fn diag_read(&self,id:usize,buf:&mut [u8])->Result<(),crate::syscall::SysError>{self.direct_read_block(id,buf);Ok(())}')
 n='third_party/lwext4_rust/c/lwext4/src/ext4.c';p=sandbox/n;old[n]=p.read_text();p.write_text(p.read_text()+'\n'+(proto/'flush_bridge.inc').read_text())
 # Exact errno from the request-pool origin; no retries/capacity/queue changes.
 if profile=='pool':
  n='os/src/s4_block_pool.rs';old[n]='';s=(sandbox/n).read_text().replace('enum State {','enum State {')
  s=s.replace('#[derive(Clone,Copy,Debug,PartialEq,Eq)]\nenum State', '#[derive(Clone,Copy,Debug,PartialEq,Eq)]\nenum State')
  anchor='    pub fn capacity(&self)->u64{self.capacity}'
  s=s.replace(anchor,'''    fn diag(&self,site:&str){hal::println!("S4_DIAG_EAGAIN origin={} device={} capacity={} states={:?},{:?},{:?} avail={} used={} device_used={} submitted={} completed={} direct_per_slot=3 ordinary_desc=0..5 recovery_desc=6..8",site,self.id,self.capacity,self.slots[0].state,self.slots[1].state,self.slots[2].state,self.avail,self.used,unsafe{ptr_read(self.va.add(PAGE+2))},self.submitted,self.completed);}
'''+anchor)
  s=s.replace('        Err(SysError::EAGAIN)\n    }','        self.diag("reserve-no-free-slot");Err(SysError::EAGAIN)\n    }')
  s=s.replace('if self.slots[i].state!=State::Reserved{return Err(SysError::EAGAIN);}','if self.slots[i].state!=State::Reserved{self.diag("submit-not-reserved");return Err(SysError::EAGAIN);}')
  s=s.replace('if s.state!=State::Completed{return Err(SysError::EAGAIN);}','if s.state!=State::Completed{self.diag("finish-not-completed");return Err(SysError::EAGAIN);}')
  s=s.replace('        self.cancel(t)?;Err(SysError::EAGAIN)','        self.diag("sync-poll-budget-exhausted");self.cancel(t)?;Err(SysError::EAGAIN)')
  s+='\nunsafe fn ptr_read(p:*const u8)->u16{core::ptr::read_volatile(p.cast::<u16>())}\n';(sandbox/n).write_text(s)
 for name in ['os/src/s4_pool_probe.rs']:
  old[name]='';shutil.copy2(proto/'probe.rs',sandbox/name)
 lines=[]
 for n,a in old.items():
  for l in difflib.unified_diff(a.splitlines(True),(sandbox/n).read_text().splitlines(True),fromfile='a/'+n if a else '/dev/null',tofile='b/'+n):lines.append(l if l.endswith('\n')else l+'\n\\ No newline at end of file\n')
 patch.write_text(''.join(lines))
