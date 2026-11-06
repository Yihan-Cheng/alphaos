//! Synchronous actual device audit before user tasks; never starts a reclaim batch.
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use crate::{drivers::block::BLOCK_DEVICE, fs::ext4::disk::Disk};
use lwext4_rust::{KernelDevOp, Ext4BlockWrapper, bindings::*};
static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static CALLS: AtomicUsize = AtomicUsize::new(0);
static PAGES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
pub fn allocation() { if ACTIVE.load(SeqCst) { ALLOCS.fetch_add(1,SeqCst); } }
pub fn share(pages: usize) { if ACTIVE.load(SeqCst) { CALLS.fetch_add(1,SeqCst); PAGES.fetch_add(pages,SeqCst); let live=LIVE.fetch_add(pages,SeqCst)+pages; PEAK.fetch_max(live,SeqCst); } }
pub fn unshare(pages: usize) { if ACTIVE.load(SeqCst) { assert!(LIVE.fetch_sub(pages,SeqCst)>=pages); } }
fn measure<F: FnOnce() -> i32>(label: &str, f: F, expected: i32) {
    for v in [&ALLOCS,&CALLS,&PAGES,&LIVE,&PEAK] {v.store(0,SeqCst);}
    ACTIVE.store(true,SeqCst); let rc=f(); ACTIVE.store(false,SeqCst);
    assert_eq!(rc,expected); assert_eq!(LIVE.load(SeqCst),0);
    hal::println!("S4_DEVICE_IO label={} rc={} heap_allocations={} share_calls={} pages_requested={} peak_pages={}",label,rc,ALLOCS.load(SeqCst),CALLS.load(SeqCst),PAGES.load(SeqCst),PEAK.load(SeqCst));
}
pub fn run() {
    let device=BLOCK_DEVICE.clone(); assert!(device.buffer_cache().is_none());
    let mut disk=Disk::new(device.clone());
    let mut iface: ext4_blockdev_iface=unsafe {core::mem::zeroed()};
    iface.ph_bsize=512; iface.p_user=(&mut disk as *mut Disk).cast();
    let mut bd: ext4_blockdev=unsafe {core::mem::zeroed()}; bd.bdif=&mut iface;
    assert_eq!(unsafe {Ext4BlockWrapper::<Disk>::dev_open(&mut bd)},0);
    let mut buf=[0u8;4096];
    measure("c_read_512",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bread(&mut bd,buf.as_mut_ptr().cast(),0,1)},0);
    measure("c_read_4096",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bread(&mut bd,buf.as_mut_ptr().cast(),0,8)},0);
    let saved=buf;
    // Identical bytes only, and the runner always uses QEMU -snapshot.
    measure("c_write_4096",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bwrite(&mut bd,buf.as_ptr().cast(),0,8)},0);
    measure("flush",|| <Disk as KernelDevOp>::flush(&mut disk).map(|_|0).unwrap_or_else(|e|e),0);
    let end=device.size() as usize/512;
    measure("c_read_device_eio",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bread(&mut bd,buf.as_mut_ptr().cast(),end as u64,1)},EIO as i32);
    measure("c_write_device_eio",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bwrite(&mut bd,buf.as_ptr().cast(),end as u64,1)},EIO as i32);
    measure("c_read_after_eio",|| unsafe {Ext4BlockWrapper::<Disk>::dev_bread(&mut bd,buf.as_mut_ptr().cast(),0,8)},0);
    assert_eq!(buf,saved);
    hal::println!("S4_DEVICE_PASS real_device=1 c_error_propagation=1 readback=1 recovery_started=0");
}
