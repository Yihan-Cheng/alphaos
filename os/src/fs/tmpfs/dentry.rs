// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::{sync::Arc, vec::Vec};

use crate::{fs::{tmpfs::{file::TmpFile, inode::TmpInode}, vfs::{inode::InodeMode, Dentry, DentryInner, DentryState, File}, OpenFlags, SuperBlock}, syscall::SysError};



/// tmp file system
pub struct TmpDentry {
    pub(crate) inner: DentryInner,
}

// Arc header included. Crossing this limit doubles the buddy size class.
const _: () = assert!(size_of::<TmpDentry>() + 2 * size_of::<usize>() <= 128);

unsafe impl Send for TmpDentry {}
unsafe impl Sync for TmpDentry {}

impl TmpDentry {
    /// Construct an unpublished regular file after reserving directory space.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn new_child(
        name: crate::fs::vfs::dentry::EntryName, parent: &Arc<dyn Dentry>, inode: Arc<TmpInode>,
    ) -> Result<Arc<Self>, SysError> {
        let child = Arc::try_new(Self { inner: DentryInner::positive(name, parent, inode) })
            .map_err(|_| SysError::ENOMEM)?;
        Ok(child)
    }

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

impl Dentry for TmpDentry {
    #[cfg(not(feature = "smp"))]
    fn spare_leaf(self: Arc<Self>) -> Option<Arc<TmpDentry>> { Some(self) }
    #[cfg(not(feature = "smp"))]
    fn owned_tmp_entry(&mut self) -> Option<&mut DentryInner> { Some(&mut self.inner) }

    fn stable_children(&self) -> bool { true }
    fn dentry_inner(&self) -> &DentryInner {
        &self.inner
    }
    fn path(&self) -> alloc::string::String {
        if let Some(parent) = self.parent() {
            let mut path = parent.path();
            if !path.ends_with('/') {
                path.push('/');
            }
            path.push_str(&self.name());
            path
        } else if self.name().starts_with("/memfd:") {
            self.name()
        } else {
            alloc::string::String::from("/")
        }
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

    fn open_with_flags(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        if flags.contains(OpenFlags::O_TMPFILE) {
            let file = self.open(flags)?;
            file.set_flags(flags);
            return Some(file);
        }
        assert!(self.state() == DentryState::USED);
        Some(Arc::new(TmpFile::with_flags(self, flags)))
    }

    /// tmpfs should support O_TMPFILE open flags
    /// Create an unnamed temporary regular file.  The pathname
    /// argument specifies a directory; an unnamed inode will be
    /// created in that directory's filesystem.  Anything written
    /// to the resulting file will be lost when the last file
    /// descriptor is closed, unless the file is given a name.
    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        assert!(self.state() == DentryState::USED);
        if flags.contains(OpenFlags::O_TMPFILE) {
            // only the fd table will hold the file
            let sb = self.inode().unwrap().inode_inner().super_block.clone().unwrap();
            let new_inode = TmpInode::new(sb, InodeMode::FILE);
            let new_dentry = TmpDentry::new("unname,shit!", None);
            new_dentry.set_inode(new_inode);
            new_dentry.set_state(DentryState::NEGATIVE); // cannot use dir to find it
            return Some(Arc::new(TmpFile::new(new_dentry)));
        }

        Some(Arc::new(TmpFile::new(self)))
    }

    fn children_resident(&self) -> bool { true }

    fn populate_child(self: Arc<Self>, _name: &str) -> Result<(), SysError> {
        // All tmpfs children are already in memory. new_neg_dentry checks
        // that the parent is a directory.
        Ok(())
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        if let Some(inode) = self.inode() {
            if !inode.inode_type().contains(InodeMode::DIR) {
                return Err(SysError::ENOTDIR)
            }
        }
        let mut child_dentrys: Vec<Arc<dyn Dentry>> = Vec::new();
        for (_, child) in self.children().iter() {
            if child.state() == DentryState::NEGATIVE {
                continue;
            }
            child_dentrys.push(child.clone());
        }
        Ok(child_dentrys)
    }
    fn new_neg_dentry(self: Arc<Self>, name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let inode = self.inode().unwrap();
        if !inode.inode_type().contains(InodeMode::DIR) {
            return Err(SysError::ENOTDIR)
        }
        let neg_dentry = Arc::try_new(Self {
            inner: DentryInner::new(name, Some(self))
        }).map_err(|_| SysError::ENOMEM)?;
        neg_dentry.set_state(DentryState::NEGATIVE);
        Ok(neg_dentry)
    }
    fn clear_inode(&self) {
        // like tmpfile(), its ok to read / write the file
        // even it is unlink, as long as someone owns the file (like fd table)
        // since in tmpfs, dentry is the only thing that holds inode
        // should not drop inode here.
        self.set_state(DentryState::NEGATIVE);
    }
}