// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::sync::atomic::AtomicUsize;

use alloc::sync::Arc;
use async_trait::async_trait;
use alloc::boxed::Box;

use crate::{fs::{vfs::{file::SeekFrom, Dentry, File, FileInner, Inode}, OpenFlags, SuperBlock}, sync::{mutex::SpinNoIrqLock, UPSafeCell}, syscall::SysError};


// A closed description can donate its allocation, never its dentry,
// open flags, byte offset, mount or inode. An occupied slot owns the
// only reference, including weak references, to this empty shell.
#[cfg(not(feature = "smp"))]
static LAST_CLOSED: crate::sync::mutex::SpinLock<Option<Arc<TmpFile>>> =
    crate::sync::mutex::SpinLock::new(None);

pub struct TmpFile {
    inner: Option<UPSafeCell<FileInner>>,
    inode: Option<Arc<dyn Inode>>,
    mount: Option<Arc<dyn SuperBlock>>,
    // Set only when installing a newly reset regular tmpfs leaf. Survives
    // dup and fork; distinct from dynamic permissions and reference counts.
    #[cfg(not(feature = "smp"))]
    created_leaf: bool,
}

unsafe impl Send for TmpFile {}
unsafe impl Sync for TmpFile {}

impl TmpFile {

    // A successful close in the short entry cannot release a live object.
    // Require a live ordinary link and an external dentry owner before
    // dropping the references to the inode, mount and directory entry.
    #[cfg(not(feature = "smp"))]
    #[inline]
    fn resident_close(&self) -> bool {
        let Some(inode) = self.inode.as_ref() else { return false; };
        if !self.created_leaf && !inode.as_tmp().is_some_and(|tmp|
            tmp.inode_type() == crate::fs::vfs::inode::InodeMode::FILE) { return false; }
        Arc::strong_count(inode) > 1
            && Arc::strong_count(&self.file_inner().dentry) > 1
            && self.mount.as_ref().is_some_and(|m| Arc::strong_count(m) > 1)
    }

    // The fd table stays locked throughout. Prove unique ownership
    // before detaching anything from the file. A failed close leaves
    // the fd, poll bits, offset and pool untouched.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn close_cached(table: &mut crate::task::fs::FdTable, fd: usize) -> Option<()> {
        let mut slot = LAST_CLOSED.lock();
        if slot.is_some() { return None; }
        let desc = table.fd_table.get_mut(fd)?;
        // An installed description may have outlived its directory entry.
        if !desc.as_ref()?.file.as_tmp_file()?.resident_close() { return None; }
        let mut info = desc.take()?;
        let mut file = info.file.into_tmp_file().unwrap();
        // Check exclusivity on the actual typed owner. Restore the exact
        // descriptor (including flags) on a dup or weak-reference miss.
        let Some(tmp) = crate::fs::vfs::dentry::exclusive_leaf::<_, false>(&mut file) else {
            info.file = file;
            *desc = Some(info);
            return None;
        };
        let detached = (tmp.inner.take(), tmp.inode.take(), tmp.mount.take());
        table.mark_free(fd);
        *slot = Some(file);
        drop(slot);
        drop(detached);
        Some(())
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn readable_cache(&self) -> Option<&crate::fs::page::cache::PageCache> {
        if !self.allows_stream(false) { return None; }
        self.inode.as_deref()?.as_tmp()?.readable_cache()
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn resident_first_write(&self, buf: &[u8], copy: usize, proof: &mut [usize; 16]) -> bool {
        use crate::fs::vfs::fstype::MountFlags;
        let Some(tmp) = self.inode.as_deref().and_then(Inode::as_tmp) else { return false; };
        if !self.allows_stream(true) || self.pos() != 0
            || tmp.inode_type() != crate::fs::vfs::inode::InodeMode::FILE
            || !self.mount.as_ref().is_some_and(|m| !m.inner().mount_flags().contains(MountFlags::MS_RDONLY))
            || !tmp.try_write_resident(buf, copy) { return false; }
        tmp.inode_inner().set_mtime(crate::fs::vfs::inode::resident_time(proof));
        self.set_pos(buf.len());
        true
    }

    // vector_dispatch has checked stream permissions and both iovecs.
    // The offset must already equal EOF, so O_APPEND agrees with it.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn try_append_pair(&self, left: &[u8], right: &[u8]) -> Option<usize> {
        use crate::fs::vfs::fstype::MountFlags;
        if self.mount.as_ref()?.inner().mount_flags().contains(MountFlags::MS_RDONLY) {
            return None;
        }
        let tmp = self.inode.as_deref()?.as_tmp()?;
        let pos = self.pos();
        let n = tmp.append_pair_in_page(pos, left, right)?;
        tmp.inode_inner().update_mtime();
        self.set_pos(pos + n);
        Some(n)
    }

    /// Construct an TmpFile from a dentry
    pub fn new(dentry: Arc<dyn Dentry>) -> Self {
        Self::with_flags(dentry, OpenFlags::empty())
    }

    pub(super) fn with_flags(dentry: Arc<dyn Dentry>, flags: OpenFlags) -> Self {
        let inode = dentry.inode();
        Self::with_inode(dentry, flags, inode)
    }

    pub(crate) fn with_inode(
        dentry: Arc<dyn Dentry>, flags: OpenFlags, inode: Option<Arc<dyn Inode>>,
    ) -> Self {
        let mount = inode.as_ref().and_then(|inode| {
            inode.inode_inner().super_block.as_ref().and_then(|sb| sb.upgrade())
        });
        Self::on_mount(dentry, flags, inode, mount)
    }

    pub(crate) fn on_mount(
        dentry: Arc<dyn Dentry>, flags: OpenFlags, inode: Option<Arc<dyn Inode>>,
        mount: Option<Arc<dyn SuperBlock>>,
    ) -> Self {
        Self {
            inode,
            mount,
            #[cfg(not(feature = "smp"))]
            created_leaf: false,
            inner: Some(UPSafeCell::new(FileInner {
                offset: AtomicUsize::new(0),
                dentry,
                flags: crate::fs::vfs::file::FileFlags::new(flags),
            })),
        }
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn open_leaf(dentry: Arc<dyn Dentry>, flags: OpenFlags, inode: Arc<dyn Inode>,
        mount: Arc<dyn SuperBlock>) -> Result<Arc<dyn File>, SysError> {
        if let Some(file) = LAST_CLOSED.lock().take() {
            return Ok(Self::attach(file, dentry, flags, inode, mount, false));
        }
        Self::allocate_open(dentry, flags, inode, mount)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn spare_ready() -> bool { LAST_CLOSED.lock().is_some() }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(in crate::fs) fn reserve_spare() -> Option<impl FnOnce(
        Arc<dyn Dentry>, OpenFlags, Arc<dyn Inode>, Arc<dyn SuperBlock>,
    ) -> Arc<TmpFile>> {
        // Reserve before removing a directory leaf, with one lock acquisition.
        // A caller can only consume this uniquely owned shell, never clone it.
        let file = LAST_CLOSED.lock().take()?;
        Some(move |dentry, flags, inode, mount| Self::attach(file, dentry, flags, inode, mount, true))
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn attach(mut file: Arc<TmpFile>, dentry: Arc<dyn Dentry>, flags: OpenFlags, inode: Arc<dyn Inode>,
        mount: Arc<dyn SuperBlock>, created_leaf: bool) -> Arc<TmpFile> {
        // SAFETY: recycle_closed proved exclusivity including weak
        // references before detaching all three owners. No alias
        // to a closed description is ever published by the pool.
        debug_assert!(Arc::get_mut(&mut file).is_some());
        let tmp = unsafe { Arc::get_mut_unchecked(&mut file) };
        debug_assert!(tmp.inner.is_none() && tmp.inode.is_none() && tmp.mount.is_none());
        debug_assert!(!created_leaf || inode.as_tmp().is_some_and(|tmp|
            tmp.inode_type() == crate::fs::vfs::inode::InodeMode::FILE));
        // The close path clears all three owning fields before placing
        // this shell in LAST_CLOSED. Initialize them as a single fresh
        // description, without running three redundant old-owner drops.
        let fresh = Self {
            created_leaf,
            inode: Some(inode),
            mount: Some(mount),
            inner: Some(UPSafeCell::new(FileInner {
                offset: AtomicUsize::new(0),
                dentry,
                flags: crate::fs::vfs::file::FileFlags::new(flags),
            })),
        };
        // tmp is exclusive and contains only empty options and a bool.
        // No live FileInner, inode or mount is lost by forgetting it.
        core::mem::forget(core::mem::replace(tmp, fresh));
        file
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn allocate_open(dentry: Arc<dyn Dentry>, flags: OpenFlags, inode: Arc<dyn Inode>,
        mount: Arc<dyn SuperBlock>) -> Result<Arc<dyn File>, SysError> {
        Ok(Arc::try_new(Self::on_mount(dentry, flags, Some(inode), Some(mount)))
            .map_err(|_| SysError::ENOMEM)?)
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn recycle_closed(file: Arc<dyn File>) {
        // Non-tmp files may run arbitrary destructors. Drop them before
        // taking the pool lock, and always prove uniqueness after narrowing.
        let Some(mut file) = file.into_tmp_file() else { return; };
        // dup, fork, mmap and pending async operations can all keep an
        // open description alive. Never detach anything in that case.
        let mut slot = LAST_CLOSED.lock();
        if slot.is_some() { return; }
        let Some(tmp) = Arc::get_mut(&mut file) else { return; };
        let detached = (tmp.inner.take(), tmp.inode.take(), tmp.mount.take());
        *slot = Some(file);
        // Final releases may invoke filesystem destructors.
        drop(slot);
        drop(detached);
    }

    pub fn new_arc(dentry: Arc<dyn Dentry>) -> Arc<Self> {
        Arc::new(Self::new(dentry))
    }
}

use crate::fs::vfs::file::{ImmediateIo, PollIo, StreamTarget};

impl ImmediateIo for TmpFile {
    fn read_now(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        let pos = self.pos();
        let inode = self.inode.as_deref().ok_or(SysError::ENOENT)?;
        let size = if let Some(tmp) = inode.as_tmp() {
            tmp.read_cached(pos, buf)
        } else if let Some(zero) = inode.downcast_ref::<crate::fs::devfs::zero::ZeroInode>() {
            zero.read_stream(buf)
        } else {
            inode.access()?;
            inode.read_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        self.set_pos(pos + size);
        Ok(size)
    }

    fn write_now(&self, buf: &[u8]) -> Result<usize, SysError> {
        let inode = self.inode.as_deref().ok_or(SysError::ENOENT)?;
        let tmp = inode.as_tmp();
        let pos = if self.flags().contains(OpenFlags::O_APPEND) {
            let end = tmp.map_or_else(|| self.size(), |tmp| tmp.inode_inner().size());
            self.set_pos(end);
            end
        } else {
            self.pos()
        };
        let size = if let Some(tmp) = tmp {
            let written = tmp.write_on_mount(pos, buf, self.mount.as_deref())?;
            if written > 0 {
                tmp.inode_inner().update_mtime();
            }
            written
        } else {
            inode.modified()?;
            inode.write_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        self.set_pos(pos + size);
        Ok(size)
    }
}

#[async_trait]
impl File for TmpFile {
    #[cfg(not(feature = "smp"))]
    fn as_tmp_file(&self) -> Option<&TmpFile> { Some(self) }
    #[cfg(not(feature = "smp"))]
    fn unique_tmp_file(&mut self) -> Option<&mut TmpFile> { Some(self) }
    #[cfg(not(feature = "smp"))]
    fn into_tmp_file(self: Arc<Self>) -> Option<Arc<TmpFile>> { Some(self) }
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }
    #[inline]
    fn checked_stream(&self, write: bool) -> Result<StreamTarget<'_>, SysError> {
        if !self.allows_stream(write) { return Err(SysError::EBADF); }
        // Synthetic files share TmpFile but generate their contents on
        // demand. In particular procfs fdinfo can re-enter the fd table.
        // Do not poll them while start_stream borrows the description.
        if let Some(inode) = self.inode.as_deref() {
            if inode.as_tmp().is_some() {
                return Ok(StreamTarget::Immediate(self));
            }
            if !write {
                if let Some(zero) = inode.downcast_ref::<crate::fs::devfs::zero::ZeroInode>() {
                    return Ok(StreamTarget::ZeroRead(self, zero));
                }
            }
            if inode.supports_borrowed_stream() {
                return Ok(StreamTarget::Immediate(self));
            }
        }
        Ok(StreamTarget::Deferred(None))
    }


    fn sync_read_at(&self, offset: usize, buf: &mut [u8]) -> Option<Result<usize, SysError>> {
        self.inode.as_deref().and_then(Inode::as_tmp).map(|tmp| Ok(tmp.read_cached(offset, buf)))
    }

    fn sync_write_at(&self, offset: usize, buf: &[u8]) -> Option<Result<usize, SysError>> {
        self.inode.as_deref().and_then(Inode::as_tmp).map(|tmp| {
            tmp.write_on_mount(offset, buf, self.mount.as_deref()).map(|written| {
                if written > 0 {
                    tmp.inode_inner().update_mtime();
                }
                written
            })
        })
    }

    fn uses_default_poll(&self) -> bool {
        true
    }

    fn file_inner(&self) -> &FileInner {
        self.inner.as_ref().expect("open tmpfs description").exclusive_access()
    }
    fn borrowed_stat_inode(&self) -> Option<&dyn Inode> {
        // Procfs fdinfo and other synthetic files may look up another fd.
        Some(self.inode.as_deref()?.as_tmp()?)
    }
    fn stat(&self) -> Result<crate::fs::Kstat, SysError> {
        Ok(self.inode.as_deref().ok_or(SysError::ENOENT)?.getattr())
    }
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        self.inode.clone().ok_or(SysError::ENOENT)
    }
    fn allows_stream(&self, write: bool) -> bool {
        let flags = self.flags();
        !flags.contains(OpenFlags::O_PATH)
            && if write { flags.writable() } else { flags.readable() }
    }
    fn readable(&self) -> bool {
        self.flags().readable()
    }
    fn writable(&self) -> bool {
        self.flags().writable()
    }
    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        let inode = self.inode.as_ref().ok_or(SysError::ENOENT)?;
        inode.access()?;
        if let Some(tmp) = inode.as_tmp() {
            return Ok(tmp.read_cached(offset, buf));
        }
        let size = if inode.cache().is_some() {
            inode.clone().cache_read_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.read_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        Ok(size)
    }
    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        let inode = self.inode.as_ref().ok_or(SysError::ENOENT)?;
        inode.modified()?;
        if let Some(tmp) = inode.as_tmp() {
            return tmp.write_on_mount(offset, buf, self.mount.as_deref());
        }
        let size = if inode.cache().is_some() {
            inode.clone().cache_write_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.write_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        Ok(size)
    }
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        self.read_now(buf)
    }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        self.write_now(buf)
    }
}


impl Drop for TmpFile {
    fn drop(&mut self) {
        crate::syscall::ofd::release(self);
    }
}
