//! Bounded first adapter: a fixed-length file, one owning VM, shared aliases.
//! Other VMs/lifecycle mutations are not admitted by this private test adapter.
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool,AtomicUsize,Ordering::SeqCst};
use crate::{fs::{page::{cache::PageCache,page::Page},vfs::Inode},syscall::SysError};
use hal::{addr::{VirtPageNum,VirtPageNumHal},pagetable::PageTableEntryHal};

pub struct FileState {pub cache:Arc<PageCache>,busy:AtomicBool,slot:u32,key:[u64;3]}
impl FileState {
 pub fn open(path:&str)->Result<Arc<Self>,SysError>{
  extern "C"{fn s4_file_open(p:*const core::ffi::c_char,key:*mut u64,slot:*mut u32)->i32;}
  static ROOT:crate::sync::mutex::SpinNoIrqLock<[Option<Arc<FileState>>;4]>=crate::sync::mutex::SpinNoIrqLock::new([None,None,None,None]);
  let path=alloc::ffi::CString::new(path).map_err(|_|SysError::EINVAL)?;
  let mut key=[0u64;3];let mut slot=0;
  if unsafe{s4_file_open(path.as_ptr(),key.as_mut_ptr(),&mut slot)}!=0{return Err(SysError::EIO);}
  let candidate=Arc::new(Self{cache:Arc::new(PageCache::new()),busy:AtomicBool::new(false),slot,key});
  let mut root=ROOT.lock();
  if let Some(existing)=&root[slot as usize]{assert_eq!(existing.key,key);return Ok(existing.clone());}
  root[slot as usize]=Some(candidate.clone());Ok(candidate)
 }
 pub fn read(&self,offset:usize,buf:&mut [u8])->Result<usize,i32>{self.io(false,offset,buf.as_mut_ptr(),buf.len())}
 pub fn write(&self,offset:usize,buf:&[u8])->Result<usize,i32>{self.io(true,offset,buf.as_ptr()as *mut u8,buf.len())}
 fn io(&self,write:bool,offset:usize,buf:*mut u8,len:usize)->Result<usize,i32>{
  extern "C"{fn s4_file_io(slot:u32,write:i32,off:u64,buf:*mut u8,len:usize,done:*mut usize)->i32;}
  let mut done=0;let e=unsafe{s4_file_io(self.slot,write as i32,offset as u64,buf,len,&mut done)};
  if e!=0{Err(e)}else{Ok(done)}
 }
 pub fn sync(&self,inode:&dyn Inode)->Result<(),SysError>{
  if self.busy.swap(true,SeqCst){return Err(SysError::EAGAIN);}
  let result=(||{
   // Copy handles under a short index lock, drop before VM or I/O.
   let pages:alloc::vec::Vec<_>=self.cache.get_pages().lock().iter().map(|(o,p)|(*o,p.clone())).collect();
   for (offset,page) in pages {
    if !page.is_dirty(){continue;}
    let mut snapshot=[0u8;4096];
    page.s4_closed.store(true,SeqCst);
    let gen=page.s4_generation.load(SeqCst);
    let task=crate::task::current_task().ok_or(SysError::EIO)?;
    let aliases=task.get_vm_space().lock().s4_reprotect(page.ppn());
    hal::println!("S4_PAGE_ARM page={} generation={} aliases={} tlb=done",page.ppn().0,gen,aliases);
    // No yield from close through copy: real user instructions cannot run on this CPU.
    snapshot.copy_from_slice(page.get_slice::<u8>());
    page.s4_closed.store(false,SeqCst);
    hal::println!("S4_PAGE_SNAPSHOT generation={} first={} last={}",gen,snapshot[0],snapshot[4095]);
    let count=4096.min(self.cache.end().saturating_sub(offset));
    let n=inode.write_at(offset,&snapshot[..count]).map_err(|_|SysError::EIO)?;
    if n!=count{return Err(SysError::EIO);}
    // Dirty acknowledgement is after the mount barrier, in acknowledge().
    page.s4_written.store(gen,SeqCst);
   }
   Ok(())
  })();
  self.busy.store(false,SeqCst);result
 }
 pub fn acknowledge(&self)->Result<(),SysError>{
  extern "C"{fn s4_file_raw(slot:u32,buf:*mut u8)->i32;}
  let mut raw=[0u8;4096];
  if unsafe{s4_file_raw(self.slot,raw.as_mut_ptr())}!=0{return Err(SysError::EIO);}
  hal::println!("S4_RAW_FILE mount={} inode={} incarnation={} first={} last={} all_equal={}",self.key[0],self.key[1],self.key[2],raw[0],raw[4095],raw.iter().all(|b|*b==raw[0]));
  for (_,page) in self.cache.get_pages().lock().iter(){
   if page.s4_generation.load(SeqCst)==page.s4_written.load(SeqCst){page.set_clean();}
  }
  Ok(())
 }
}
