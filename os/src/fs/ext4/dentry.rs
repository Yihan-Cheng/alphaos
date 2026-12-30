// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
use crate::{fs::{ext4::Ext4File, vfs::{inode::InodeMode, Dentry, DentryInner, DentryState, File, DCACHE}, OpenFlags, SuperBlock}, syscall::SysError};

use alloc::{sync::Arc, vec::Vec};
use log::info;

use lwext4_rust::InodeTypes;

/// ext4 file system dentry implement for VFS
pub struct Ext4Dentry {
    inner: DentryInner,
}

unsafe impl Send for Ext4Dentry {}
unsafe impl Sync for Ext4Dentry {}

impl Ext4Dentry {
    pub fn new(
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
    ) -> Arc<dyn Dentry> {
        let dentry = Arc::new(Self {
            inner: DentryInner::new(name, parent)
        });
        dentry
    }
}

impl Dentry for Ext4Dentry {
    fn stable_children(&self) -> bool { true }
    fn dentry_inner(&self) -> &DentryInner {
        &self.inner
    }
    fn new(&self,
        name: &str,
        parent: Option<Arc<dyn Dentry>>,
    ) -> Arc<dyn Dentry> {
        let dentry = Arc::new(Self {
            inner: DentryInner::new(name, parent)
        });
        dentry
    }
    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        assert!(self.state() == DentryState::USED);
        let (readable, writable) = flags.read_write();
        Some(Arc::new(Ext4File::new(readable, writable, self.clone())))
    }
    fn populate_child(self: Arc<Self>, name: &str) -> Result<(), SysError> {
        let inode = self.inode().ok_or(SysError::ENOENT)?;
        if !inode.inode_type().is_dir() {
            return Err(SysError::ENOTDIR);
        }
        if name != ".." {
            if let Some(child_inode) = inode.lookup(name) {
                let child = self.new(name, Some(self.clone()));
                child.set_inode(child_inode);
                child.set_state(DentryState::USED);
                self.add_child(child.clone());
                let path = child.path();
                DCACHE.lock().insert(path, child);
            }
        }
        Ok(())
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        let inode = self.inode().ok_or(SysError::ENOENT)?;
        if !inode.inode_type().is_dir() {
            return Err(SysError::ENOTDIR);
        }
        // try to update
        for name in inode.ls() {
            // skip the . and ..
            if name == "." || name == ".." {
                continue;
            }

            if let Some(_child_dentry) = self.get_child(&name) {
                // do nothing 
            } else {
                // not find in the mem
                // try to find by IO
                log::debug!("look up name: {}", name);
                let Some(child_inode) = inode.lookup(&name) else { continue };
                let child_dentry = self.new(
                    &name,
                    Some(self.clone()),
                );
                child_dentry.set_inode(child_inode);
                child_dentry.set_state(DentryState::USED);
                self.add_child(child_dentry.clone());
                DCACHE.lock().insert(child_dentry.path(), child_dentry.clone());
            }
        }
        // A directory cursor must see the same order on the first and subsequent reads.
        Ok(self.children().into_values()
            .filter(|child| child.state() != DentryState::NEGATIVE)
            .collect())
    }

    fn new_neg_dentry(self: Arc<Self>, name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let neg_dentry = Arc::new(Self {
            inner: DentryInner::new(name, Some(self.clone()))
        });
        neg_dentry.set_state(DentryState::NEGATIVE);
        Ok(neg_dentry)
    }
}
