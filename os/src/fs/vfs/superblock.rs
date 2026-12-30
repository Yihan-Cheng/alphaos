// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! vfs super block
//! 
use core::{mem::MaybeUninit, sync::atomic::{AtomicU32, AtomicUsize, Ordering}};

use alloc::sync::{Arc, Weak};
use spin::Once;

use crate::devices::BlockDevice;
use crate::fs::vfs::Inode;

use super::fstype::{FSType, MountFlags};
use super::Dentry;

/// the base of super block of all file system
pub struct SuperBlockInner {
    /// the block device fs using
    pub device: Option<Arc<dyn BlockDevice>>,
    /// file system type
    pub fs_type: Weak<dyn FSType>,
    /// the root dentry to the mount point
    pub root: Once<Arc<dyn Dentry>>,
    mount_flags: Arc<AtomicU32>,
    id: u32,
    pub page_quota: Option<Arc<PageQuota>>,
}

impl SuperBlockInner {
    /// create a super block inner with device
    pub fn new(device: Option<Arc<dyn BlockDevice>>, fs_type: Arc<dyn FSType>) -> Self {
        static NEXT_FS_ID: AtomicU32 = AtomicU32::new(1);
        Self {
            id: NEXT_FS_ID.fetch_add(1, Ordering::Relaxed),
            device,
            fs_type: Arc::downgrade(&fs_type),
            root: Once::new(),
            mount_flags: Arc::new(AtomicU32::new(0)),
            page_quota: None,
        }
    }

    pub fn filesystem_id(&self) -> [i32; 2] {
        [self.id as i32, 0]
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn shared_flags(&self) -> Arc<AtomicU32> { self.mount_flags.clone() }

    pub fn mount_flags(&self) -> MountFlags {
        MountFlags::from_bits_truncate(self.mount_flags.load(Ordering::Acquire))
    }

    pub fn set_mount_flags(&self, flags: MountFlags) {
        self.mount_flags.store(flags.bits(), Ordering::Release);
    }
}

pub struct PageQuota {
    limit: usize,
    used: AtomicUsize,
}

impl PageQuota {
    pub fn new(limit: usize) -> Self {
        Self { limit, used: AtomicUsize::new(0) }
    }

    pub fn reserve(&self, pages: usize) -> bool {
        self.used.fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
            (pages <= self.limit - used).then(|| used + pages)
        }).is_ok()
    }

    pub fn release(&self, pages: usize) {
        self.used.fetch_sub(pages, Ordering::AcqRel);
    }

    pub fn counts(&self) -> (usize, usize) {
        (self.limit, self.limit - self.used.load(Ordering::Acquire))
    }
}

pub struct BlockUsage {
    pub block_size: u32,
    pub blocks: u64,
    pub free: u64,
}

/// super block trait left for file system implement
pub trait SuperBlock: Send + Sync {
    /// get the inner data of superblock
    fn inner(&self) -> &SuperBlockInner;
    /// set root
    fn set_root_dentry(&self, root: Arc<dyn Dentry>) {
        self.inner().root.call_once(|| root);
    }
    fn block_usage(&self) -> Result<Option<BlockUsage>, crate::syscall::SysError> {
        Ok(None)
    }

    fn finish_unmount(&self) -> Result<(), crate::syscall::SysError> { Ok(()) }
    /// get root dir inode (will only use construct)
    fn get_root_inode(&'static self, name: &str) -> Arc<dyn Inode>;
}

impl dyn SuperBlock {
    /// get the root dentry
    pub fn root(&self) -> Arc<dyn Dentry> {
        self.inner().root.get().unwrap().clone()
    }
}

impl<T: Send + Sync + 'static> SuperBlock for MaybeUninit<T> {
    fn inner(&self) -> &SuperBlockInner {
        todo!()
    }

    fn set_root_dentry(&self, _root: Arc<dyn Dentry>) {
        todo!()
    }

    fn get_root_inode(&'static self, _name: &str) -> Arc<dyn Inode> {
        todo!()
    }
}