// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::sync::Arc;

use crate::{devices::BlockDevice, fs::{vfs::{fstype::{FSType, FSTypeInner, MountFlags}, inode::InodeMode, Dentry, DCACHE}, SuperBlock, SuperBlockInner}};

use super::{dentry::TmpDentry, inode::TmpInode, superblock::TmpSuperBlock};


pub struct TmpFSType {
    inner: FSTypeInner,
}

impl TmpFSType {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: FSTypeInner::new("tmpfs"),
        })
    }

    pub fn create_mount(
        fs_type: Arc<dyn FSType>,
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
        mode: InodeMode,
        flags: MountFlags,
        max_pages: Option<usize>,
        dev: Option<Arc<dyn BlockDevice>>,
    ) -> Arc<dyn SuperBlock> {
        let mut inner = SuperBlockInner::new(dev, fs_type);
        inner.set_mount_flags(flags);
        inner.page_quota = max_pages.map(crate::fs::vfs::superblock::PageQuota::new).map(Arc::new);
        let sb = TmpSuperBlock::new(inner);
        let root = TmpDentry::new(name, parent);
        root.set_inode(TmpInode::new(Arc::downgrade(&sb), InodeMode::DIR | mode));
        sb.set_root_dentry(root);
        sb
    }
}

impl FSType for TmpFSType {
    fn inner(&self) -> &FSTypeInner {
        &self.inner
    }

    fn mount(&'static self, name: &str, parent: Option<Arc<dyn Dentry>>, flags: MountFlags, dev: Option<Arc<dyn BlockDevice>>) -> Option<Arc<dyn Dentry>> {
        let fs_type = unsafe {
            let ptr: *const dyn FSType = self;
            Arc::from_raw(ptr)
        };
        let sb = Self::create_mount(fs_type.clone(), name, parent, InodeMode::empty(), flags, None, dev);
        core::mem::forget(fs_type);
        let root_dentry = sb.root();
        DCACHE.lock().insert(root_dentry.path(), root_dentry.clone());
        self.add_sb(&root_dentry.path(), sb);
        Some(root_dentry)
    }

    fn kill_sb(&self) -> isize {
        todo!()
    }
}
