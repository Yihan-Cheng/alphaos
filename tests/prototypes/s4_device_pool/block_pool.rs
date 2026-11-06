//! AlphaOS private, fixed-shape block queue. Wire layout follows VirtIO 1.1 2.6/5.2.
//! No vendor queue implementation is copied. Single CPU, no I/O from interrupts.
#[cfg(feature="smp")]
compile_error!("S4 bounded block prototype is single CPU only");
use alloc::boxed::Box;
use core::{cell::UnsafeCell, ptr::{self,NonNull}, sync::atomic::{AtomicUsize,Ordering,fence}};
use hal::addr::{PhysAddrHal,PhysPageNumHal,RangePPNHal};
use virtio_drivers::{Hal,BufferDirection,transport::{Transport,DeviceStatus}};
use crate::{mm::{allocator::frames_alloc_clean,FrameTracker},syscall::SysError};
pub const SLOTS:usize=3;
pub const PAGE:usize=4096;
pub const MAX_DATA:usize=4096;
pub const QUEUE:usize=16;
pub const DMA_PAGES:usize=11;
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Class { Ordinary,Recovery }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Op { Read,Write,Flush }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Ticket { device:usize,slot:usize,generation:u64 }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
enum State { Free,Reserved,Submitted,Completed }
#[repr(C)]
#[derive(Clone,Copy)]
struct Descriptor { addr:u64,len:u32,flags:u16,next:u16 }
#[derive(Clone,Copy)]
struct Mapping { cpu:usize,len:usize,pa:usize,output:bool,live:bool }
impl Mapping { const EMPTY:Self=Self{cpu:0,len:0,pa:0,output:false,live:false}; }
struct Slot {
    generation:u64,state:State,op:Op,len:usize,cancelled:bool,error:Option<SysError>,
    header:[u8;16],status:u8,data:[u8;MAX_DATA],mapping:[Mapping;3],
}
impl Slot {
    fn new()->Self {Self{generation:0,state:State::Free,op:Op::Read,len:0,cancelled:false,error:None,
        header:[0;16],status:255,data:[0;MAX_DATA],mapping:[Mapping::EMPTY;3]}}
}
struct Context { mappings:*mut [Mapping;3],pa:usize,va:*mut u8 }
struct Current(UnsafeCell<Option<Context>>);
// SAFETY: activated only during non-yielding single-CPU driver operations; no IRQ users.
unsafe impl Sync for Current {}
static CURRENT:Current=Current(UnsafeCell::new(None));
static DEVICE_ID:AtomicUsize=AtomicUsize::new(1);
struct Active;
impl Active {
    unsafe fn enter(mappings:*mut [Mapping;3],pa:usize,va:*mut u8)->Self {
        assert!((*CURRENT.0.get()).is_none());
        *CURRENT.0.get()=Some(Context{mappings,pa,va}); Self
    }
}
impl Drop for Active {fn drop(&mut self){unsafe{*CURRENT.0.get()=None;}}}
/// This HAL has no fallback allocator. Every share must match an admitted slot mapping.
pub struct BlockHal;
unsafe impl Hal for BlockHal {
    fn dma_alloc(_:usize,_:BufferDirection)->(usize,NonNull<u8>){panic!("queue DMA must be preallocated")}
    unsafe fn dma_dealloc(_:usize,_:NonNull<u8>,_:usize)->i32{panic!("queue DMA owned by driver")}
    unsafe fn mmio_phys_to_virt(_:usize,_:usize)->NonNull<u8>{panic!("transport mapping is separate")}
    unsafe fn share(buffer:NonNull<[u8]>,direction:BufferDirection)->usize {
        let c=(*CURRENT.0.get()).as_mut().expect("share without complete request reservation");
        let b=buffer.as_ref();
        let maps=&mut *c.mappings;
        let i=maps.iter().position(|m|m.cpu==b.as_ptr() as usize&&m.len==b.len()&&!m.live).expect("share outside registered slot");
        let output=matches!(direction,BufferDirection::DeviceToDriver);
        assert_eq!(maps[i].output,output); assert!(!matches!(direction,BufferDirection::Both));
        let dst=core::slice::from_raw_parts_mut(c.va.add(i*PAGE),b.len());
        if output {dst.fill(if i==2 {255}else{0});} else {dst.copy_from_slice(b);}
        maps[i].pa=c.pa+i*PAGE;maps[i].live=true;
        crate::s4_pool_probe::shared();maps[i].pa
    }
    unsafe fn unshare(pa:usize,mut buffer:NonNull<[u8]>,direction:BufferDirection) {
        let c=(*CURRENT.0.get()).as_mut().expect("unshare without request owner");
        let b=buffer.as_mut(); let maps=&mut *c.mappings;
        let i=maps.iter().position(|m|m.pa==pa&&m.cpu==b.as_ptr() as usize&&m.len==b.len()&&m.live).expect("stale or foreign completion mapping");
        assert_eq!(maps[i].output,matches!(direction,BufferDirection::DeviceToDriver));
        if maps[i].output {b.copy_from_slice(core::slice::from_raw_parts(c.va.add(i*PAGE),b.len()));}
        maps[i].live=false;
    }
}
pub struct Driver<T:Transport> {
    transport:T,_frames:FrameTracker,slots:Box<[Slot;SLOTS]>,pa:usize,va:*mut u8,
    id:usize,capacity:u64,flush:bool,readonly:bool,avail:u16,used:u16,fault:bool,
    pub submitted:usize,pub completed:usize,pub cancelled_completed:usize,pub cancelled_errors:usize,pub first_error:Option<SysError>,
}
// SAFETY: driver has one static device owner, all mutation stays in single-CPU execution context.
unsafe impl<T:Transport> Send for Driver<T> {}
impl<T:Transport> Driver<T> {
    pub fn new(mut transport:T)->Result<Self,SysError> {
        let frames=frames_alloc_clean(DMA_PAGES).ok_or(SysError::ENOMEM)?;
        let pa=frames.range_ppn.start.start_addr().0;
        let va=frames.range_ppn.get_slice_mut::<u8>().as_mut_ptr();
        let slots=Box::try_new([Slot::new(),Slot::new(),Slot::new()]).map_err(|_|SysError::ENOMEM)?;
        transport.set_status(DeviceStatus::empty());
        transport.set_status(DeviceStatus::ACKNOWLEDGE|DeviceStatus::DRIVER);
        let offered=transport.read_device_features();
        // No indirect or event-index negotiation. Both target architectures are little endian.
        let features=offered&((1<<5)|(1<<9)|(1<<32));
        transport.write_driver_features(features);
        transport.set_status(DeviceStatus::ACKNOWLEDGE|DeviceStatus::DRIVER|DeviceStatus::FEATURES_OK);
        if !transport.get_status().contains(DeviceStatus::FEATURES_OK){return Err(SysError::EIO);}
        transport.set_guest_page_size(PAGE as u32);
        if transport.queue_used(0)||transport.max_queue_size(0)<QUEUE as u32{return Err(SysError::EIO);}
        let capacity=transport.read_consistent(||{
            Ok(transport.read_config_space::<u32>(0)? as u64 | ((transport.read_config_space::<u32>(4)? as u64)<<32))
        }).map_err(|_|SysError::EIO)?;
        // Legacy and modern transport both accept this contiguous layout.
        transport.queue_set(0,QUEUE as u32,pa,pa+256,pa+PAGE);
        transport.finish_init();
        Ok(Self{transport,_frames:frames,slots,pa,va,id:DEVICE_ID.fetch_add(1,Ordering::Relaxed),capacity,
            flush:features&(1<<9)!=0,readonly:features&(1<<5)!=0,avail:0,used:0,fault:false,submitted:0,completed:0,cancelled_completed:0,cancelled_errors:0,first_error:None})
    }
    pub fn capacity(&self)->u64{self.capacity}
    pub fn flush_supported(&self)->bool{self.flush}
    pub fn allocated_bytes(&self)->usize{core::mem::size_of::<[Slot;SLOTS]>()}
    pub fn driver_bytes(&self)->usize{core::mem::size_of::<Self>()}
    fn index(&self,t:Ticket)->Result<usize,SysError>{
        if t.device!=self.id||t.slot>=SLOTS{return Err(SysError::EINVAL);}
        let s=&self.slots[t.slot];
        if s.state==State::Free||s.generation!=t.generation{return Err(SysError::EINVAL);}
        Ok(t.slot)
    }
    pub fn reserve(&mut self,class:Class)->Result<Ticket,SysError>{
        if self.fault{return Err(SysError::EIO);}
        let range=match class {Class::Ordinary=>0..2,Class::Recovery=>2..3};
        for i in range {
            let s=&mut self.slots[i];
            if s.state==State::Free {
                s.generation=s.generation.checked_add(1).ok_or(SysError::EIO)?;
                s.state=State::Reserved;s.cancelled=false;s.error=None;
                return Ok(Ticket{device:self.id,slot:i,generation:s.generation});
            }
        }
        Err(SysError::EAGAIN)
    }
    /// Caller may keep a Reserved slot across all commands of its registered recovery batch.
    pub fn submit(&mut self,t:Ticket,op:Op,sector:usize,write:&[u8],len:usize)->Result<(),SysError>{
        let i=self.index(t)?;
        if self.fault{return Err(SysError::EIO);}
        if self.slots[i].state!=State::Reserved{return Err(SysError::EAGAIN);}
        if op==Op::Flush {
            if len!=0||!write.is_empty(){return Err(SysError::EINVAL);}
            if !self.flush{return Err(SysError::EOPNOTSUPP);}
            // A flush must follow all prior writes, not race another live write.
            if self.slots.iter().any(|s|s.state==State::Submitted&&s.op==Op::Write){return Err(SysError::EAGAIN);}
        } else if len==0||len>MAX_DATA||len%512!=0 || (op==Op::Write&&write.len()!=len) || (op==Op::Read&&!write.is_empty()) {
            return Err(SysError::EINVAL);
        }
        if op==Op::Write&&self.readonly{return Err(SysError::EROFS);}
        // Do not accept a new write before an outstanding flush finishes.
        if op==Op::Write&&self.slots.iter().any(|s|s.state==State::Submitted&&s.op==Op::Flush){return Err(SysError::EAGAIN);}
        let pa=self.pa+2*PAGE+i*3*PAGE;let va=unsafe{self.va.add(2*PAGE+i*3*PAGE)};
        let s=&mut self.slots[i];s.op=op;s.len=len;s.status=255;s.error=None;
        s.header[..4].copy_from_slice(&(match op{Op::Read=>0u32,Op::Write=>1,Op::Flush=>4}).to_le_bytes());
        s.header[4..8].fill(0);s.header[8..].copy_from_slice(&(if op==Op::Flush{0}else{sector as u64}).to_le_bytes());
        if op==Op::Write{s.data[..len].copy_from_slice(write);} else{s.data[..len].fill(0);}
        s.mapping=[Mapping{cpu:s.header.as_ptr() as usize,len:16,pa:0,output:false,live:false},
            Mapping{cpu:s.data.as_ptr() as usize,len,pa:0,output:op==Op::Read,live:false},
            Mapping{cpu:&s.status as *const u8 as usize,len:1,pa:0,output:true,live:false}];
        unsafe{
            let _active=Active::enter(&mut s.mapping,pa,va);
            let header=BlockHal::share(NonNull::from(&s.header[..]),BufferDirection::DriverToDevice);
            let data=if op!=Op::Flush{BlockHal::share(NonNull::from(&s.data[..len]),if op==Op::Read{BufferDirection::DeviceToDriver}else{BufferDirection::DriverToDevice})}else{0};
            let status=BlockHal::share(NonNull::from(core::slice::from_ref(&s.status)),BufferDirection::DeviceToDriver);
            let first=(i*3) as u16;
            ptr::write_volatile(self.va.cast::<Descriptor>().add(first as usize),Descriptor{addr:header as u64,len:16,flags:1,next:if op==Op::Flush{first+2}else{first+1}});
            if op!=Op::Flush{ptr::write_volatile(self.va.cast::<Descriptor>().add(first as usize+1),Descriptor{addr:data as u64,len:len as u32,flags:1|if op==Op::Read{2}else{0},next:first+2});}
            ptr::write_volatile(self.va.cast::<Descriptor>().add(first as usize+2),Descriptor{addr:status as u64,len:1,flags:2,next:0});
            s.state=State::Submitted;
            ptr::write_volatile(self.va.add(256+4+(self.avail as usize%QUEUE)*2).cast::<u16>(),first);
            fence(Ordering::SeqCst);self.avail=self.avail.wrapping_add(1);
            ptr::write_volatile(self.va.add(258).cast::<u16>(),self.avail);
        }
        self.submitted+=1;fence(Ordering::SeqCst);self.transport.notify(0);Ok(())
    }
    /// One bounded completion pass. No caller reference is retained in a submitted slot.
    pub fn poll(&mut self)->Result<bool,SysError>{
        if self.fault{return Err(SysError::EIO);}
        let next=unsafe{ptr::read_volatile(self.va.add(PAGE+2).cast::<u16>())};
        if next==self.used{return Ok(false);}
        fence(Ordering::SeqCst);
        if next.wrapping_sub(self.used) as usize>SLOTS{self.fault=true;return Err(SysError::EIO);}
        let p=unsafe{self.va.add(PAGE+4+(self.used as usize%QUEUE)*8)};
        let head=unsafe{ptr::read_volatile(p.cast::<u32>())} as usize;
        let used_len=unsafe{ptr::read_volatile(p.add(4).cast::<u32>())} as usize;
        if head>=9||head%3!=0||self.slots[head/3].state!=State::Submitted{self.fault=true;return Err(SysError::EIO);}
        let i=head/3;let s=&mut self.slots[i];
        unsafe {
            let _active=Active::enter(&mut s.mapping,self.pa+2*PAGE+i*3*PAGE,self.va.add(2*PAGE+i*3*PAGE));
            BlockHal::unshare(s.mapping[0].pa,NonNull::from(&mut s.header[..]),BufferDirection::DriverToDevice);
            if s.op!=Op::Flush{BlockHal::unshare(s.mapping[1].pa,NonNull::from(&mut s.data[..s.len]),if s.op==Op::Read{BufferDirection::DeviceToDriver}else{BufferDirection::DriverToDevice});}
            BlockHal::unshare(s.mapping[2].pa,NonNull::from(core::slice::from_mut(&mut s.status)),BufferDirection::DeviceToDriver);
        }
        s.error=match s.status {0=>None,2=>Some(SysError::EOPNOTSUPP),_=>Some(SysError::EIO)};
        let expected=if s.op==Op::Read{s.len+1}else{1};
        if s.error.is_none()&&used_len!=expected{s.error=Some(SysError::EIO);}
        if self.first_error.is_none(){self.first_error=s.error;}
        self.used=self.used.wrapping_add(1);self.completed+=1;
        self.transport.ack_interrupt();
        if s.cancelled {if s.error.is_some(){self.cancelled_errors+=1;}s.state=State::Free;self.cancelled_completed+=1;}else{s.state=State::Completed;}
        Ok(true)
    }
    pub fn finish(&mut self,t:Ticket,out:&mut [u8])->Result<(),SysError>{
        let i=self.index(t)?;let s=&mut self.slots[i];
        if s.state!=State::Completed{return Err(SysError::EAGAIN);}
        if s.error.is_none()&&s.op==Op::Read&&out.len()!=s.len{return Err(SysError::EINVAL);}
        let error=s.error;
        if error.is_none()&&s.op==Op::Read{out.copy_from_slice(&s.data[..s.len]);}
        s.state=State::Reserved;s.len=0;
        match error{Some(e)=>Err(e),None=>Ok(())}
    }
    pub fn cancel(&mut self,t:Ticket)->Result<(),SysError>{
        let i=self.index(t)?;let s=&mut self.slots[i];
        if s.state==State::Submitted{s.cancelled=true;}else{s.state=State::Free;}
        Ok(())
    }
    pub fn pending(&self,t:Ticket)->Result<bool,SysError>{Ok(self.slots[self.index(t)?].state==State::Submitted)}
    pub fn sync(&mut self,class:Class,op:Op,sector:usize,read:&mut [u8],write:&[u8])->Result<(),SysError>{
        let t=self.reserve(class)?;let len=if op==Op::Read{read.len()}else if op==Op::Write{write.len()}else{0};
        if let Err(e)=self.submit(t,op,sector,write,len){self.cancel(t)?;return Err(e);}
        // Existing C boundary is synchronous. Bound polling; uncertain timeout retains ownership.
        for _ in 0..2_000_000 {
            self.poll()?;
            if !self.pending(t)?{let r=self.finish(t,read);self.cancel(t)?;return r;}
            core::hint::spin_loop();
        }
        self.cancel(t)?;Err(SysError::EAGAIN)
    }
}
impl<T:Transport> Drop for Driver<T>{fn drop(&mut self){
    assert!(!self.slots.iter().any(|s|s.state==State::Submitted),"device owner cannot drop pending DMA");
    self.transport.queue_unset(0);assert!(!self.transport.queue_used(0));
}}
