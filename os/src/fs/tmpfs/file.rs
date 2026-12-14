use core::sync::atomic::AtomicUsize;

use alloc::sync::Arc;
use async_trait::async_trait;
use alloc::boxed::Box;

use crate::{fs::{vfs::{file::SeekFrom, Dentry, File, FileInner, Inode}, OpenFlags, SuperBlock}, sync::{mutex::SpinNoIrqLock, UPSafeCell}, syscall::SysError};


pub struct TmpFile {
    inner: UPSafeCell<FileInner>,
    inode: Option<Arc<dyn Inode>>,
    _mount: Option<Arc<dyn SuperBlock>>,
}

unsafe impl Send for TmpFile {}
unsafe impl Sync for TmpFile {}

impl TmpFile {
    /// Construct an TmpFile from a dentry
    pub fn new(dentry: Arc<dyn Dentry>) -> Self {
        let inode = dentry.inode();
        let mount = inode.as_ref().and_then(|inode| {
            inode.inode_inner().super_block.as_ref().and_then(|sb| sb.upgrade())
        });
        Self {
            inode,
            _mount: mount,
            inner: UPSafeCell::new(FileInner { 
                offset: AtomicUsize::new(0), 
                dentry, 
                flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::empty()),
            }),
        }
    }

    pub fn new_arc(dentry: Arc<dyn Dentry>) -> Arc<Self> {
        Arc::new(Self::new(dentry))
    }
}

use crate::fs::vfs::file::PollIo;

impl PollIo for TmpFile {
    fn poll_read(&self, _cx: &mut core::task::Context<'_>, buf: &mut [u8]) -> core::task::Poll<Result<usize, SysError>> {
        let inode = self.inode()?;
        inode.access()?;
        log::debug!("[Tmp file] read start from pos {}", self.pos());
        let size = if inode.cache().is_some() {
            inode.cache_read_at(self.pos(), buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.read_at(self.pos(), buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        self.seek(SeekFrom::Current(size as i64)).expect("seek failed");
        log::debug!("finish, return {size}");
        core::task::Poll::Ready(Ok(size))
    }

    fn poll_write(&self, _cx: &mut core::task::Context<'_>, buf: &[u8]) -> core::task::Poll<Result<usize, SysError>> {
        if self.flags().contains(OpenFlags::O_APPEND) {
            self.set_pos(self.size());
        }
        let pos = self.pos();
        log::debug!("[Tmp file] writing {}, state: {:?}", self.dentry().unwrap().path(), self.dentry().unwrap().state());
        let inode = self.inode()?;
        inode.modified()?;
        let size = if inode.cache().is_some() {
            inode.cache_write_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        } else {
            inode.write_at(pos, buf).map_err(|errno| SysError::from_repr(errno.abs()).unwrap_or(SysError::EIO))?
        };
        log::debug!("[Tmp file] set pos at {}", pos + size);
        self.set_pos(pos + size);
        core::task::Poll::Ready(Ok(size))
    }
}

#[async_trait]
impl File for TmpFile {
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }

    fn uses_default_poll(&self) -> bool {
        true
    }

    fn file_inner(&self) -> &FileInner {
        self.inner.exclusive_access()
    }
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        self.inode.clone().ok_or(SysError::ENOENT)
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
