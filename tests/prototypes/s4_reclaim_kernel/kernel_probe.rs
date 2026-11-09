//! Narrow same-mount empty-inode recovery fixture. No FileState/user-cancel integration.
use alloc::{boxed::Box,sync::Arc};
use core::{ffi::{c_void,c_char},sync::atomic::{AtomicBool,AtomicUsize,Ordering::SeqCst}};
use lwext4_rust::{bindings::*,KernelDevOp,Ext4BlockWrapper};
use crate::{devices::{BlockDevice,DEVICE_MANAGER,DeviceMajor},fs::ext4::disk::Disk};
static DEVICE:AtomicBool=AtomicBool::new(false);
static CHAIN:AtomicBool=AtomicBool::new(false);
static HEAP:AtomicUsize=AtomicUsize::new(0);
static FRAMES:AtomicUsize=AtomicUsize::new(0);
static REQUESTS:AtomicUsize=AtomicUsize::new(0);
static CHAIN_HEAP:AtomicUsize=AtomicUsize::new(0);
static CHAIN_FRAMES:AtomicUsize=AtomicUsize::new(0);
static C_ALLOCS:AtomicUsize=AtomicUsize::new(0);
static FIRST_FILE:AtomicUsize=AtomicUsize::new(0);
static FIRST_LINE:AtomicUsize=AtomicUsize::new(0);
static BARRIERS:AtomicUsize=AtomicUsize::new(0);
static BARRIER_ERRORS:AtomicUsize=AtomicUsize::new(0);
static RESERVES:AtomicUsize=AtomicUsize::new(0);
static RETIRES:AtomicUsize=AtomicUsize::new(0);
pub fn deny_heap()->bool{if CHAIN.load(SeqCst){CHAIN_HEAP.fetch_add(1,SeqCst);}if DEVICE.load(SeqCst){HEAP.fetch_add(1,SeqCst);true}else{false}}
pub fn deny_frames()->bool{if CHAIN.load(SeqCst){CHAIN_FRAMES.fetch_add(1,SeqCst);}if DEVICE.load(SeqCst){FRAMES.fetch_add(1,SeqCst);true}else{false}}
pub fn shared(){}
pub fn background(){} // All supported callbacks are synchronous; no unknown I/O is retired.
pub fn device_begin(){assert!(!DEVICE.swap(true,SeqCst));}
pub fn device_end(){assert!(DEVICE.swap(false,SeqCst));REQUESTS.fetch_add(1,SeqCst);}
unsafe fn disk<'a>(bd:*mut ext4_blockdev)->&'a mut Disk {&mut *((*(*bd).bdif).p_user as *mut Disk)}
#[no_mangle]
pub unsafe extern "C" fn alpha_kernel_mount_trace(stage:u32,result:i32,bd:*mut ext4_blockdev){
    hal::println!("S4_RECLAIM_MOUNT stage={} result={} refctr={} block_size={} part_size={}",stage,result,(*(*bd).bdif).ph_refctr,(*(*bd).bdif).ph_bsize,(*bd).part_size);
}
#[no_mangle]
pub unsafe extern "C" fn alpha_kernel_reserve(bd:*mut ext4_blockdev)->i32 {
    match disk(bd).reserve_recovery(){Ok(())=>{RESERVES.fetch_add(1,SeqCst);0},Err(e)=>e}
}
#[no_mangle]
pub extern "C" fn alpha_kernel_begin(){assert!(!CHAIN.swap(true,SeqCst));}
#[no_mangle]
pub unsafe extern "C" fn alpha_kernel_retire(bd:*mut ext4_blockdev){
    disk(bd).release_recovery().unwrap();RETIRES.fetch_add(1,SeqCst);assert!(CHAIN.swap(false,SeqCst));
}
#[no_mangle]
pub unsafe extern "C" fn alpha_recovery_barrier(bd:*mut ext4_blockdev)->i32{
    assert!(disk(bd).has_recovery());BARRIERS.fetch_add(1,SeqCst);
    match disk(bd).recovery_barrier(){Ok(())=>0,Err(e)=>{BARRIER_ERRORS.fetch_add(1,SeqCst);e}}
}
extern "C"{fn malloc(n:usize)->*mut c_void;fn realloc(p:*mut c_void,n:usize)->*mut c_void;}
fn c_allocation(file:*const c_char,line:u32){if CHAIN.load(SeqCst){C_ALLOCS.fetch_add(1,SeqCst);if FIRST_FILE.load(SeqCst)==0{FIRST_FILE.store(file as usize,SeqCst);FIRST_LINE.store(line as usize,SeqCst);}}}
#[no_mangle]
pub unsafe extern "C" fn alpha_trace_malloc(n:usize,file:*const c_char,line:u32)->*mut c_void{c_allocation(file,line);malloc(n)}
#[no_mangle]
pub unsafe extern "C" fn alpha_trace_calloc(m:usize,n:usize,file:*const c_char,line:u32)->*mut c_void{c_allocation(file,line);let size=m.checked_mul(n).unwrap();let p=malloc(size);core::ptr::write_bytes(p as *mut u8,0,size);p}
#[no_mangle]
pub unsafe extern "C" fn alpha_trace_realloc(p:*mut c_void,n:usize,file:*const c_char,line:u32)->*mut c_void{c_allocation(file,line);realloc(p,n)}
#[repr(C)]#[derive(Default)]
struct View {phase:u32,written:u32,uncertain:u32,active:u32,error:i32,inode:u32,pins:u32,identity_state:u32,mem_sb:u32,disk_sb:u32,disk_bg:u32,bitmap_free:u32,inode_used:u32,mem_bg:u32,serial:u64,error_seq:u64,bitmap_lba:u64,group_lba:u64}
extern "C"{fn alpha_kernel_setup(bd:*mut ext4_blockdev)->i32;fn alpha_kernel_release()->i32;fn alpha_kernel_tick()->i32;fn alpha_kernel_view(v:*mut View)->i32;fn alpha_kernel_gate()->i32;fn alpha_kernel_finish(noflush:u32)->i32;fn alpha_kernel_raw_hashes(out:*mut u32)->i32;}
fn view()->View{let mut v=View::default();assert_eq!(unsafe{alpha_kernel_view(&mut v)},0);v}
fn trace(label:&str,v:&View){hal::println!("S4_RECLAIM_STATE label={} phase={} confirmed={} uncertain={} active={} error={} error_seq={} inode={} pins={} identity_state={} mem_sb={} disk_sb={} disk_bg={} bitmap_free={} inode_used={} mem_bg={} serial={}",label,v.phase,v.written,v.uncertain,v.active,v.error,v.error_seq,v.inode,v.pins,v.identity_state,v.mem_sb,v.disk_sb,v.disk_bg,v.bitmap_free,v.inode_used,v.mem_bg,v.serial);}
pub fn run(){
    let dev:Arc<dyn BlockDevice>=DEVICE_MANAGER.lock().find_dev_by_major(DeviceMajor::Block).into_iter().filter_map(|d|d.as_blk()).find(|d|d.size()==32*1024*1024).unwrap();
    let mut tag=[0u8;512];dev.bounded_read(0,&mut tag).unwrap();assert_eq!(&tag[..4],b"S4RK");let mode=tag[4];
    let mut owner=Box::try_new(Disk::new(dev.clone())).unwrap();
    let mut iface:ext4_blockdev_iface=unsafe{core::mem::zeroed()};let mut cache:ext4_bcache=unsafe{core::mem::zeroed()};let mut buffer=[0u8;512];
    iface.ph_bsize=512;iface.p_user=(&mut *owner as *mut Disk).cast();iface.ph_bbuf=buffer.as_mut_ptr();
    iface.open=Some(Ext4BlockWrapper::<Disk>::dev_open);iface.close=Some(Ext4BlockWrapper::<Disk>::dev_close);iface.bread=Some(Ext4BlockWrapper::<Disk>::dev_bread);iface.bwrite=Some(Ext4BlockWrapper::<Disk>::dev_bwrite);
    let mut bd:ext4_blockdev=unsafe{core::mem::zeroed()};bd.bdif=&mut iface;bd.bc=&mut cache;
    assert_eq!(unsafe{alpha_kernel_setup(&mut bd)},0);
    let before=view();trace("before-release",&before);assert_eq!(before.group_lba,1);assert_eq!(before.bitmap_free,before.disk_bg);assert_eq!(before.disk_bg,before.disk_sb);assert_eq!(before.disk_sb,before.mem_sb);assert_eq!(before.inode_used,1);
    let mut original_hashes=[0u32;3];if mode==3{assert_eq!(unsafe{alpha_kernel_raw_hashes(original_hashes.as_mut_ptr())},0);}
    if mode!=3{assert_eq!(<Disk as KernelDevOp>::flush(&mut owner),Ok(0));} // arm the host's state-2 fault rules AFTER fixture setup
    let first=unsafe{alpha_kernel_release()};let failed=view();trace("after-release",&failed);
    if mode==3{
        assert_eq!(first,95);assert_eq!(failed.active,0);assert_eq!(failed.phase,0);assert_eq!(failed.bitmap_free,before.bitmap_free);assert_eq!(failed.disk_bg,before.disk_bg);assert_eq!(failed.disk_sb,before.disk_sb);assert_eq!(failed.mem_sb,before.mem_sb);assert_eq!(failed.inode_used,1);assert_eq!(failed.pins,1);assert!(!owner.has_recovery());
        let mut hashes=[0u32;3];assert_eq!(unsafe{alpha_kernel_raw_hashes(hashes.as_mut_ptr())},0);assert_eq!(hashes,original_hashes);
        hal::println!("S4_RECLAIM_NO_FLUSH_REJECT raw_metadata_hashes_match=1 unchanged_bitmap=1 unchanged_counts=1 token_retained=1");
    }else{
        if mode==0{assert_eq!(first,0);}else{
            assert_eq!(first,5);assert_eq!(failed.active,1);assert_eq!(failed.phase,2);assert_eq!(failed.error,5);assert_eq!(failed.error_seq,1);assert_eq!(failed.pins,1);assert_eq!(failed.identity_state,2);assert!(owner.has_recovery());
            assert_eq!(dev.s4_reserve(crate::s4_block_pool::Class::Recovery),Err(crate::syscall::SysError::EAGAIN));
            assert_eq!(unsafe{alpha_kernel_gate()},0);
            if mode==1{assert_eq!(failed.written,1);assert_eq!(failed.bitmap_free,before.bitmap_free+1);assert_eq!(failed.disk_bg,before.disk_bg);assert_eq!(failed.disk_sb,before.disk_sb);
                assert_eq!(unsafe{alpha_kernel_tick()},5);let repeat=view();trace("repeat-EIO-barrier",&repeat);assert_eq!(repeat.active,1);assert_eq!(repeat.written,15);assert_eq!(repeat.error_seq,1);assert_eq!(unsafe{alpha_kernel_gate()},0);
            }else{assert_eq!(failed.written,15);assert_eq!(failed.bitmap_free,failed.disk_bg);assert_eq!(failed.disk_bg,failed.disk_sb);}
            assert_eq!(unsafe{alpha_kernel_tick()},0);
        }
        let done=view();trace("verified",&done);assert_eq!(done.active,0);assert_eq!(done.phase,0);assert_eq!(done.written,15);assert_eq!(done.bitmap_free,before.bitmap_free+1);assert_eq!(done.disk_sb,done.bitmap_free);assert_eq!(done.disk_bg,done.bitmap_free);assert_eq!(done.mem_sb,done.bitmap_free);assert_eq!(done.inode_used,0);assert!(!owner.has_recovery());
        if mode!=0{assert_eq!(done.error,5);assert_eq!(done.error_seq,1);}
    }
    assert!(!CHAIN.load(SeqCst));assert_eq!(HEAP.load(SeqCst),0);assert_eq!(FRAMES.load(SeqCst),0);
    if FIRST_FILE.load(SeqCst)!=0{let file=unsafe{core::ffi::CStr::from_ptr(FIRST_FILE.load(SeqCst) as *const c_char)};hal::println!("S4_RECLAIM_CHAIN_ALLOCATION file={:?} line={}",file,FIRST_LINE.load(SeqCst));}
    hal::println!("S4_RECLAIM_ALLOCATION_AUDIT chain_heap={} chain_frames={} c_allocations={} device_heap={} device_frames={} reserved_requests={} barriers={} barrier_errors={} reserves={} retires={}",CHAIN_HEAP.load(SeqCst),CHAIN_FRAMES.load(SeqCst),C_ALLOCS.load(SeqCst),HEAP.load(SeqCst),FRAMES.load(SeqCst),REQUESTS.load(SeqCst),BARRIERS.load(SeqCst),BARRIER_ERRORS.load(SeqCst),RESERVES.load(SeqCst),RETIRES.load(SeqCst));
    assert_eq!(CHAIN_HEAP.load(SeqCst),0);assert_eq!(CHAIN_FRAMES.load(SeqCst),0);assert_eq!(C_ALLOCS.load(SeqCst),0);
    assert_eq!(unsafe{alpha_kernel_finish((mode==3) as u32)},0);
    let t=dev.s4_reserve(crate::s4_block_pool::Class::Recovery).unwrap();dev.s4_cancel(t).unwrap();
    hal::println!("S4_RECLAIM_PASS mode={} real_c=1 real_device=1 independent_counters=1 reuse_verified=1 normal_unmount=1 complete=1",mode);
    unsafe{<hal::instruction::Instruction as hal::instruction::InstructionHal>::shutdown(false)}
}
