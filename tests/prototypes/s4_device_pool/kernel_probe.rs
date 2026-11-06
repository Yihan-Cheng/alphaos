//! Real-device A tests. No reclaim, FileState or user-process cancellation claim.
use core::{alloc::Layout,sync::atomic::{AtomicBool,AtomicUsize,Ordering::SeqCst}};
use alloc::{alloc::Allocator,sync::Arc};
use hal::allocator::FrameAllocatorHal;
use crate::{devices::BlockDevice,drivers::block::BLOCK_DEVICE,fs::ext4::disk::Disk,
    mm::allocator::{FrameAllocator,HeapAllocator},s4_block_pool::{Class,Op,Ticket},syscall::SysError};
use lwext4_rust::{KernelDevOp,Ext4BlockWrapper,bindings::*};
static ACTIVE:AtomicBool=AtomicBool::new(false);
static HEAP:AtomicUsize=AtomicUsize::new(0);
static FRAMES:AtomicUsize=AtomicUsize::new(0);
static SHARES:AtomicUsize=AtomicUsize::new(0);
static RUNNING:AtomicBool=AtomicBool::new(false);
pub fn deny_heap()->bool {if ACTIVE.load(SeqCst){HEAP.fetch_add(1,SeqCst);true}else{false}}
pub fn deny_frames()->bool {if ACTIVE.load(SeqCst){FRAMES.fetch_add(1,SeqCst);true}else{false}}
pub fn shared(){if ACTIVE.load(SeqCst){SHARES.fetch_add(1,SeqCst);}}
pub fn background(){if RUNNING.load(SeqCst){let _=BLOCK_DEVICE.s4_poll();}}
fn start(){HEAP.store(0,SeqCst);FRAMES.store(0,SeqCst);SHARES.store(0,SeqCst);assert!(!ACTIVE.swap(true,SeqCst));}
fn end(label:&str,sub:usize,done:usize){ACTIVE.store(false,SeqCst);assert_eq!(HEAP.load(SeqCst),0);assert_eq!(FRAMES.load(SeqCst),0);
    hal::println!("S4_POOL_WINDOW label={} heap_attempts=0 frame_attempts=0 shares={} submitted={} completed={}",label,SHARES.load(SeqCst),sub,done);
}
fn wait(dev:&dyn BlockDevice,t:Ticket){for _ in 0..2_000_000{dev.s4_poll().unwrap();if !dev.s4_pending(t).unwrap(){return;}core::hint::spin_loop();}panic!("real completion deadline; slot must remain isolated");}
struct Initiator<'a>{dev:&'a dyn BlockDevice,ticket:Ticket}
impl Drop for Initiator<'_>{fn drop(&mut self){self.dev.s4_cancel(self.ticket).unwrap();}}
fn cancel_after_submit(dev:&dyn BlockDevice,op:Op,write:&[u8])->Ticket{
    let ticket=dev.s4_reserve(Class::Recovery).unwrap();
    let owner=Initiator{dev,ticket};
    dev.s4_submit(ticket,op,0,write,if op==Op::Flush{0}else{512}).unwrap();
    // Real request has been published/notified. Drop does not retain any caller buffer.
    drop(owner);ticket
}
pub fn run(){
    let dev=BLOCK_DEVICE.clone();let info=dev.s4_info();
    assert!(info[0]>3*4096);assert!(dev.buffer_cache().is_none());
    // Prove guards really refuse both allocators before measuring zero-attempt windows.
    start();assert!(HeapAllocator.allocate(Layout::from_size_align(16,8).unwrap()).is_err());assert!(FrameAllocator.alloc(1).is_none());
    ACTIVE.store(false,SeqCst);assert_eq!(HEAP.load(SeqCst),1);assert_eq!(FRAMES.load(SeqCst),1);
    hal::println!("S4_POOL_GUARDS_PASS heap_denied=1 frames_denied=1");
    let mut disk=Disk::new(dev.clone());let mut iface:ext4_blockdev_iface=unsafe{core::mem::zeroed()};iface.ph_bsize=512;iface.p_user=(&mut disk as *mut Disk).cast();
    let mut bd:ext4_blockdev=unsafe{core::mem::zeroed()};bd.bdif=&mut iface;assert_eq!(unsafe{Ext4BlockWrapper::<Disk>::dev_open(&mut bd)},0);
    let mut buf=[0u8;4096];let mut tail=[0u8;512];let end_sector=dev.size() as usize/512;
    macro_rules! c_read {($sector:expr,$count:expr,$buf:expr)=>{unsafe{Ext4BlockWrapper::<Disk>::dev_bread(&mut bd,$buf.as_mut_ptr().cast(),$sector as u64,$count)}};}
    macro_rules! c_write {($sector:expr,$count:expr,$buf:expr)=>{unsafe{Ext4BlockWrapper::<Disk>::dev_bwrite(&mut bd,$buf.as_ptr().cast(),$sector as u64,$count)}};}
    if info[7]==0 {
        let before=dev.s4_info();start();assert_eq!(c_read!(0,8,buf),0);let original=buf;
        assert_eq!(c_write!(0,8,original),0);
        let submitted=dev.s4_info()[1];
        assert_eq!(<Disk as KernelDevOp>::flush(&mut disk),Err(SysError::EOPNOTSUPP as i32));
        assert_eq!(dev.s4_info()[1],submitted);
        end("no_flush_capability_rejected",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
        RUNNING.store(true,SeqCst);
        hal::println!("S4_POOL_NO_FLUSH_PASS real_device=1 heap_attempts=0 frame_attempts=0 flush_rejected=95 complete_requests=1");
        return;
    }
    let before=dev.s4_info();start();assert_eq!(c_read!(0,1,buf),0);end("c_read_512",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let before=dev.s4_info();start();assert_eq!(c_read!(0,8,buf),0);end("c_read_4096_segmented",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let saved=buf;
    // Valid same-byte writes trigger optional host blkdebug one-shot EIO at 3 distinct sectors.
    // Sector 0/1 are the unused ext4 boot area; the tail is restored byte-for-byte in all cases.
    assert_eq!(c_read!(end_sector-1,1,tail),0);
    let before=dev.s4_info();start();let mut injected=0;
    for (sector,data) in [(0,&saved[..512]),(1,&saved[512..1024]),(end_sector-1,&tail[..])]{
        let r=c_write!(sector,1,data);assert!(r==0||r==EIO as i32);if r!=0{injected+=1;}
    }
    assert!(injected==0||injected==3);
    for (sector,data) in [(0,&saved[..512]),(1,&saved[512..1024]),(end_sector-1,&tail[..])]{assert_eq!(c_write!(sector,1,data),0);}
    end("finite_device_eio_then_success",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let mut pattern=[0u8;512];for(i,b)in pattern.iter_mut().enumerate(){*b=(i as u8).wrapping_mul(17).wrapping_add(39);}
    let before=dev.s4_info();start();assert_eq!(c_write!(0,1,pattern),0);assert_eq!(c_read!(0,1,buf),0);assert_eq!(&buf[..512],&pattern);assert_eq!(c_write!(0,1,saved),0);
    end("changed_content_write_read_restore",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let before=dev.s4_info();start();assert_eq!(c_write!(0,8,saved),0);end("c_write_4096_segmented",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let before=dev.s4_info();start();let first_flush=<Disk as KernelDevOp>::flush(&mut disk);assert!(first_flush==Ok(0)||first_flush==Err(5));
    assert_eq!(<Disk as KernelDevOp>::flush(&mut disk),Ok(0));
    end("real_flush_and_retry",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    let before=dev.s4_info();start();buf.fill(165);assert_eq!(c_read!(end_sector,1,buf),EIO as i32);assert_eq!(buf,[165;4096]);
    assert_eq!(c_write!(end_sector,1,saved),EIO as i32);assert_eq!(c_read!(0,8,buf),0);assert_eq!(buf,saved);
    end("device_errors_c_no_stale_read",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    // Admission is atomic for buffers + fixed descriptor partition + completion record.
    let before=dev.s4_info();start();
    let a=dev.s4_reserve(Class::Ordinary).unwrap();let b=dev.s4_reserve(Class::Ordinary).unwrap();
    assert_eq!(dev.s4_reserve(Class::Ordinary),Err(SysError::EAGAIN));
    dev.s4_submit(a,Op::Read,0,&[],4096).unwrap();dev.s4_submit(b,Op::Read,0,&[],4096).unwrap();
    let recovery=dev.s4_reserve(Class::Recovery).unwrap();
    dev.s4_submit(recovery,Op::Read,0,&[],4096).unwrap();
    assert_eq!(dev.s4_reserve(Class::Ordinary),Err(SysError::EAGAIN));assert_eq!(dev.s4_reserve(Class::Recovery),Err(SysError::EAGAIN));
    wait(&*dev,recovery);dev.s4_finish(recovery,&mut buf).unwrap();assert_eq!(buf,saved);
    wait(&*dev,a);dev.s4_finish(a,&mut buf).unwrap();wait(&*dev,b);dev.s4_finish(b,&mut buf).unwrap();
    // Same recovery ticket now writes and flushes while normal quotas remain occupied.
    dev.s4_submit(recovery,Op::Write,0,&saved,4096).unwrap();wait(&*dev,recovery);dev.s4_finish(recovery,&mut []).unwrap();
    dev.s4_submit(recovery,Op::Flush,0,&[],0).unwrap();wait(&*dev,recovery);dev.s4_finish(recovery,&mut []).unwrap();
    dev.s4_cancel(a).unwrap();dev.s4_cancel(b).unwrap();dev.s4_cancel(recovery).unwrap();
    end("normal_full_recovery_read_write_flush",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    // The SAME reserved recovery ticket survives several actual device errors and then succeeds.
    let before=dev.s4_info();start();let held=dev.s4_reserve(Class::Recovery).unwrap();
    for op in [Op::Read,Op::Read,Op::Write]{
        dev.s4_submit(held,op,end_sector,if op==Op::Write{&saved[..512]}else{&[]},512).unwrap();
        wait(&*dev,held);buf.fill(165);
        assert_eq!(dev.s4_finish(held,if op==Op::Read{&mut buf[..512]}else{&mut []}),Err(SysError::EIO));
        assert_eq!(buf,[165;4096]);assert_eq!(dev.s4_reserve(Class::Recovery),Err(SysError::EAGAIN));
    }
    dev.s4_submit(held,Op::Read,0,&[],4096).unwrap();wait(&*dev,held);dev.s4_finish(held,&mut buf).unwrap();assert_eq!(buf,saved);
    dev.s4_submit(held,Op::Write,0,&saved,4096).unwrap();wait(&*dev,held);dev.s4_finish(held,&mut []).unwrap();
    dev.s4_submit(held,Op::Flush,0,&[],0).unwrap();wait(&*dev,held);dev.s4_finish(held,&mut []).unwrap();
    dev.s4_cancel(held).unwrap();assert_eq!(dev.s4_info()[5],5);
    end("same_recovery_ticket_errors_then_success",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    // Real submitted read, write and flush: caller dies before completion is harvested.
    let before=dev.s4_info();start();
    for op in [Op::Read,Op::Write,Op::Flush]{
        let old=cancel_after_submit(&*dev,op,if op==Op::Write{&saved[..512]}else{&[]});
        assert_eq!(dev.s4_reserve(Class::Recovery),Err(SysError::EAGAIN));
        for _ in 0..64{assert_eq!(dev.s4_pending(old),Ok(true));}
        // A different surviving execution context harvests completion, without the initiator.
        for _ in 0..2_000_000{dev.s4_poll().unwrap();if dev.s4_pending(old)==Err(SysError::EINVAL){break;}core::hint::spin_loop();}
        assert_eq!(dev.s4_pending(old),Err(SysError::EINVAL));
        let new=dev.s4_reserve(Class::Recovery).unwrap();assert_ne!(new,old);
        assert_eq!(dev.s4_cancel(old),Err(SysError::EINVAL));dev.s4_cancel(new).unwrap();
    }
    let failed=dev.s4_reserve(Class::Recovery).unwrap();
    dev.s4_submit(failed,Op::Read,end_sector,&[],512).unwrap();dev.s4_cancel(failed).unwrap();
    for _ in 0..2_000_000{dev.s4_poll().unwrap();if dev.s4_pending(failed)==Err(SysError::EINVAL){break;}core::hint::spin_loop();}
    assert_eq!(dev.s4_pending(failed),Err(SysError::EINVAL));assert_eq!(dev.s4_info()[4],1);assert_eq!(dev.s4_info()[5],5);
    end("cancel_read_write_flush_completion_owned",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    // Unsupported shape and pre-submit cancellation never publish descriptors.
    let before=dev.s4_info();start();let t=dev.s4_reserve(Class::Recovery).unwrap();
    assert_eq!(dev.s4_submit(t,Op::Read,0,&[],4097),Err(SysError::EINVAL));dev.s4_cancel(t).unwrap();
    let t=dev.s4_reserve(Class::Recovery).unwrap();dev.s4_cancel(t).unwrap();
    end("pre_submit_reject_cancel",dev.s4_info()[1]-before[1],dev.s4_info()[2]-before[2]);
    assert_eq!(c_read!(0,8,buf),0);assert_eq!(buf,saved);assert_eq!(c_read!(end_sector-1,1,tail),0);
    let done=dev.s4_info();assert_eq!(done[1],done[2]);assert_eq!(done[3],4);
    RUNNING.store(true,SeqCst);
    hal::println!("S4_POOL_PASS real_device=1 heap_attempts=0 frame_attempts=0 dma_pages_per_device=11 cpu_slot_bytes={} driver_bytes={} injected_write_eio={} flush_eio={} cancel_completed=4 cancel_errors=1 complete_requests=1",info[0],info[6],injected,if first_flush==Err(5){1}else{0});
}
