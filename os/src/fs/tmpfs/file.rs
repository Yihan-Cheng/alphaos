use core::sync::atomic::AtomicUsize;

use alloc::sync::Arc;
use async_trait::async_trait;
use alloc::boxed::Box;

use crate::{fs::{vfs::{file::SeekFrom, Dentry, File, FileInner, Inode}, OpenFlags, SuperBlock}, sync::{mutex::SpinNoIrqLock, UPSafeCell}, syscall::SysError};


// A closed description can donate its allocation, never its dentry,
// open flags, byte offset, mount or inode. An occupied slot owns the
// only reference, including weak references, to this empty shell.
#[cfg(not(feature = "smp"))]
static LAST_CLOSED: crate::sync::mutex::SpinLock<Option<Arc<dyn File>>> =
    crate::sync::mutex::SpinLock::new(None);

pub struct TmpFile {
    inner: Option<UPSafeCell<FileInner>>,
    inode: Option<Arc<dyn Inode>>,
    mount: Option<Arc<dyn SuperBlock>>,
}

unsafe impl Send for TmpFile {}
unsafe impl Sync for TmpFile {}

impl TmpFile {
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
            inner: Some(UPSafeCell::new(FileInner {
                offset: AtomicUsize::new(0),
                dentry,
                flags: crate::fs::vfs::file::FileFlags::new(flags),
            })),
        }
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn into_open_file(self) -> Result<Arc<dyn File>, SysError> {
        let spare = LAST_CLOSED.lock().take();
        if let Some(mut file) = spare {
            if let Some(tmp) = Arc::get_mut(&mut file).and_then(|f| f.reusable_tmp()) {
                *tmp = self;
                return Ok(file);
            }
        }
        Ok(Arc::try_new(self).map_err(|_| SysError::ENOMEM)?)
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn recycle_closed(mut file: Arc<dyn File>) {
        // dup, fork, mmap and pending async operations can all keep an
        // open description alive. Never detach anything in that case.
        let Some(tmp) = Arc::get_mut(&mut file).and_then(|f| f.reusable_tmp()) else { return; };
        tmp.inner.take();
        tmp.inode.take();
        tmp.mount.take();
        let mut slot = LAST_CLOSED.lock();
        if slot.is_none() { *slot = Some(file); }
    }

    pub fn new_arc(dentry: Arc<dyn Dentry>) -> Arc<Self> {
        Arc::new(Self::new(dentry))
    }
}

use crate::fs::vfs::file::PollIo;

impl PollIo for TmpFile {
    fn poll_read(&self, _cx: &mut core::task::Context<'_>, buf: &mut [u8]) -> core::task::Poll<Result<usize, SysError>> {
        let pos = self.pos();
        let size = if let Some(tmp) = self.inode.as_deref().and_then(Inode::as_tmp) {
            tmp.read_cached(pos, buf)
        } else {
            let inode = self.inode.as_deref().ok_or(SysError::ENOENT)?;
            inode.access()?;
            inode.read_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        self.set_pos(pos + size);
        core::task::Poll::Ready(Ok(size))
    }

    fn poll_write(&self, _cx: &mut core::task::Context<'_>, buf: &[u8]) -> core::task::Poll<Result<usize, SysError>> {
        if self.flags().contains(OpenFlags::O_APPEND) {
            self.set_pos(self.size());
        }
        let pos = self.pos();
        let size = if let Some(tmp) = self.inode.as_deref().and_then(Inode::as_tmp) {
            let written = tmp.write_on_mount(pos, buf, self.mount.as_deref())?;
            if written > 0 {
                tmp.inode_inner().update_mtime();
            }
            written
        } else {
            let inode = self.inode.as_deref().ok_or(SysError::ENOENT)?;
            inode.modified()?;
            inode.write_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        self.set_pos(pos + size);
        core::task::Poll::Ready(Ok(size))
    }
}

#[async_trait]
impl File for TmpFile {
    #[cfg(not(feature = "smp"))]
    fn reusable_tmp(&mut self) -> Option<&mut TmpFile> { Some(self) }
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }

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
        let inode = self.inode()?;
        inode.access()?;
        let size = if inode.cache().is_some() {
            inode.cache_read_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.read_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        Ok(size)
    }
    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        let inode = self.inode()?;
        inode.modified()?;
        let size = if inode.cache().is_some() {
            inode.cache_write_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.write_at(offset, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        Ok(size)
    }
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_read(cx, buf)).await
    }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_write(cx, buf)).await
    }
}
