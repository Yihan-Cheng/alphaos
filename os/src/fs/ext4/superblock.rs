//! ext4 file system implement for the VFS super block
use crate::fs::vfs::{Dentry, DentryInner, DentryState, Inode, SuperBlock, SuperBlockInner, DCACHE};
use lwext4_rust::{Ext4BlockWrapper, Ext4File, InodeTypes, KernelDevOp};
use super::{disk::Disk, Ext4Dentry};
use super::inode::Ext4Inode;
use alloc::sync::{Arc, Weak};
use alloc::ffi::CString;
use core::sync::atomic::{AtomicUsize, Ordering};
use lwext4_rust::bindings::{ext4_lock, ext4_mount_setup_locks};

// lwext4 shares its block cache and seek/read cursor between files on a mount.
// Its synchronous C operations pair these hooks before returning to the VFS.
static EXT4_ACCESS: spin::Mutex<()> = spin::Mutex::new(());
// ext4_readlink calls ext4_fread with the mount already locked. These C calls
// run synchronously on one CPU; the kernel never schedules inside a C frame.
static EXT4_DEPTH: [AtomicUsize; hal::board::MAX_PROCESSORS] =
    [const { AtomicUsize::new(0) }; hal::board::MAX_PROCESSORS];
static EXT4_LOCKS: ext4_lock = ext4_lock { lock: Some(lock_mount), unlock: Some(unlock_mount) };

unsafe extern "C" fn lock_mount() {
    let depth = &EXT4_DEPTH[crate::processor::processor::current_processor_id()];
    if depth.load(Ordering::Relaxed) == 0 {
        core::mem::forget(EXT4_ACCESS.lock());
    }
    depth.fetch_add(1, Ordering::Relaxed);
}

unsafe extern "C" fn unlock_mount() {
    let depth = &EXT4_DEPTH[crate::processor::processor::current_processor_id()];
    if depth.fetch_sub(1, Ordering::Relaxed) == 1 {
        unsafe { EXT4_ACCESS.force_unlock() };
    }
}

#[allow(dead_code)]
/// EXT4 FS super block
pub struct Ext4SuperBlock {
    /// basic data
    inner: SuperBlockInner,
    /// lwext4 object to control file system
    block: Ext4BlockWrapper<Disk>,
}

unsafe impl Send for Ext4SuperBlock {}
unsafe impl Sync for Ext4SuperBlock {}

// EXT4 FS super block implement 
impl Ext4SuperBlock {
    /// create a new ext4 super block using device
    pub fn new(inner: SuperBlockInner, mount_point: &'static str, device_name: &'static str) -> Arc<dyn SuperBlock> {
        log::info!("mount a ext fs at {}, device name {}", mount_point, device_name);
        let block_device = inner.device.as_ref().unwrap().clone();
        let disk = Disk::new(block_device);
        let block = Ext4BlockWrapper::<Disk>::new(disk, mount_point, device_name).expect("failed to create ext4fs");
        let path = CString::new(mount_point).expect("invalid ext4 mount path");
        let rc = unsafe { ext4_mount_setup_locks(path.as_ptr(), &EXT4_LOCKS) };
        assert_eq!(rc, 0, "failed to register ext4 mount lock");
        Arc::new(Self {inner, block})
    }
}

impl SuperBlock for Ext4SuperBlock {
    fn inner(&self) -> &SuperBlockInner {
        &self.inner
    }
    fn get_root_inode(&'static self, _name: &str) -> Arc<dyn Inode> {
        self.inner().root.get().unwrap().clone().inode().unwrap()
    }
}
