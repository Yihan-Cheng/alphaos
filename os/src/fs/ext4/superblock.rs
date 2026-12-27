// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
//! ext4 file system implement for the VFS super block
use crate::{fs::devfs::loop_dev::LoopMount, syscall::SysError};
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

struct AccessGuard;

impl AccessGuard {
    fn new() -> Self {
        unsafe { lock_mount(); }
        Self
    }
}

impl Drop for AccessGuard {
    fn drop(&mut self) {
        unsafe { unlock_mount(); }
    }
}

struct MountedBlock(Option<Ext4BlockWrapper<Disk>>);

impl Drop for MountedBlock {
    fn drop(&mut self) {
        let _access = AccessGuard::new();
        super::inode::namespace_change();
        drop(self.0.take());
    }
}

#[allow(dead_code)]
/// EXT4 FS super block
pub struct Ext4SuperBlock {
    /// basic data
    inner: SuperBlockInner,
    /// lwext4 object to control file system
    block: MountedBlock,
}

unsafe impl Send for Ext4SuperBlock {}
unsafe impl Sync for Ext4SuperBlock {}

// EXT4 FS super block implement 
impl Ext4SuperBlock {
    /// create a new ext4 super block using device
    pub fn new(inner: SuperBlockInner, mount_point: &'static str, device_name: &'static str) -> Arc<dyn SuperBlock> {
        log::info!("mount a ext fs at {}, device name {}", mount_point, device_name);
        let block_device = inner.device.as_ref().unwrap().clone();
        Self::mount(inner, Disk::new(block_device), mount_point, device_name, false, false)
            .expect("failed to create ext4fs")
    }

    pub fn from_loop(
        inner: SuperBlockInner, device: LoopMount, mount_point: &str, device_name: &str,
        read_only: bool, journal: bool,
    ) -> Result<Arc<dyn SuperBlock>, SysError> {
        Self::mount(inner, Disk::from_loop(device), mount_point, device_name, read_only, journal)
    }

    fn mount(
        inner: SuperBlockInner, disk: Disk, mount_point: &str, device_name: &str,
        read_only: bool, journal: bool,
    ) -> Result<Arc<dyn SuperBlock>, SysError> {
        let _access = AccessGuard::new();
        super::inode::namespace_change();
        let mut block = Ext4BlockWrapper::<Disk>::mount(disk, mount_point, device_name, read_only)
            .map_err(SysError::from_i32)?;
        let path = CString::new(mount_point).map_err(|_| SysError::EINVAL)?;
        let rc = unsafe { ext4_mount_setup_locks(path.as_ptr(), &EXT4_LOCKS) };
        if rc != 0 {
            return Err(SysError::from_i32(rc));
        }
        if journal && !read_only {
            block.start_journal().map_err(SysError::from_i32)?;
        }
        Ok(Arc::new(Self { inner, block: MountedBlock(Some(block)) }))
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
