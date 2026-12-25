//! (FileWrapper + VfsNodeOps) -> OSInodeInner
//! OSInodeInner -> OSInode

use core::cmp;
use core::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use hal::println;


use crate::fs::page::page::PAGE_SIZE;
use crate::fs::vfs::dentry::global_find_dentry;
use crate::fs::vfs::file::SeekFrom;
use crate::fs::vfs::inode::InodeMode;
use crate::fs::vfs::{Dentry, DentryState, Inode, DCACHE};
use crate::fs::FS_MANAGER;
use crate::sync::mutex::SpinNoIrqLock;
use crate::syscall::SysError;
use crate::utils::{abs_path_to_name, abs_path_to_parent};

use alloc::vec;
use alloc::{format, vec::Vec};
use alloc::string::String;
use alloc::boxed::Box;

use super::{dentry, Ext4Dentry};
use super::inode::Ext4Inode;
use super::disk::Disk;

use crate::fs::{
    vfs::{File, FileInner},
    OpenFlags,
};
use crate::sync::UPSafeCell;
use alloc::sync::Arc;
use bitflags::*;
use lazy_static::*;

use log::*;


/// A wrapper around a filesystem inode
/// to implement File trait atop
pub struct Ext4File {
    readable: bool,
    writable: bool,
    inode: Option<Arc<dyn Inode>>,
    ext4_inode: Option<Arc<Ext4Inode>>,
    inner: UPSafeCell<FileInner>,
}

unsafe impl Send for Ext4File {}
unsafe impl Sync for Ext4File {}

impl Ext4File {
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn regular_io(&self, write: bool) -> bool {
        self.allows_stream(write) && self.ext4_inode.as_ref()
            .is_some_and(|inode| inode.inode_type() == InodeMode::FILE)
    }

    /// Construct an Ext4File from a dentry
    pub fn new(readable: bool, writable: bool, dentry: Arc<dyn Dentry>) -> Self {
        let inode = dentry.inode();
        let ext4_inode = inode
            .as_ref()
            .and_then(|ino| ino.clone().downcast_arc::<Ext4Inode>().ok());
        Self {
            readable,
            writable,
            inode,
            ext4_inode,
            inner: UPSafeCell::new(FileInner { 
                offset: AtomicUsize::new(0), 
                dentry, 
                flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::empty()),
            }),
        }
    }

    /// Read all data inside a inode into vector
    pub fn read_all(&self) -> Vec<u8> {
        let inode = self.dentry().unwrap().inode().unwrap();
        let mut buffer = [0u8; PAGE_SIZE];
        let mut v: Vec<u8> = Vec::new();
        loop {
            let len = inode.clone().cache_read_at(self.pos(), &mut buffer).unwrap();
            if len == 0 {
                break;
            }
            self.seek(SeekFrom::Current(len as i64)).expect("seek failed");
            v.extend_from_slice(&buffer[..len]);
        }
        v
    }
}

use crate::fs::vfs::file::PollIo;

impl PollIo for Ext4File {
    fn poll_read(&self, _cx: &mut core::task::Context<'_>, buf: &mut [u8]) -> core::task::Poll<Result<usize, SysError>> {
        let offset = self.pos();
        if let Some(ext4) = self.ext4_inode.as_deref() {
            if let Some(size) = ext4.fast_read_at(offset, buf) {
                self.set_pos(offset + size);
                return core::task::Poll::Ready(Ok(size));
            }
        }
        let inode = self.inode()?;
        let size = inode.cache_read_at(offset, buf).map_err(SysError::from_i32)?;
        self.set_pos(offset + size);
        core::task::Poll::Ready(Ok(size))
    }

    fn poll_write(&self, _cx: &mut core::task::Context<'_>, buf: &[u8]) -> core::task::Poll<Result<usize, SysError>> {
        if self.flags().contains(OpenFlags::O_APPEND) {
            self.set_pos(self.size());
        }
        let pos = self.pos();
        if let Some(ext4) = self.ext4_inode.as_deref() {
            if let Some(res) = ext4.fast_write_at(pos, buf) {
                let size = res.map_err(SysError::from_i32)?;
                self.set_pos(pos + size);
                return core::task::Poll::Ready(Ok(size));
            }
        }
        let inode = self.inode()?;
        let size = inode.cache_write_at(pos, buf).map_err(SysError::from_i32)?;
        self.set_pos(pos + size);
        core::task::Poll::Ready(Ok(size))
    }
}

#[async_trait]
impl File for Ext4File {
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }

    fn sync_read_at(&self, offset: usize, buf: &mut [u8]) -> Option<Result<usize, SysError>> {
        if let Some(ext4) = self.ext4_inode.as_deref() {
            if let Some(size) = ext4.fast_read_at(offset, buf) {
                return Some(Ok(size));
            }
        }
        Some(self.inode().and_then(|inode| inode.cache_read_at(offset, buf).map_err(SysError::from_i32)))
    }

    fn sync_write_at(&self, offset: usize, buf: &[u8]) -> Option<Result<usize, SysError>> {
        if let Some(ext4) = self.ext4_inode.as_deref() {
            if let Some(res) = ext4.fast_write_at(offset, buf) {
                return Some(res.map_err(SysError::from_i32));
            }
        }
        Some(self.inode().and_then(|inode| inode.cache_write_at(offset, buf).map_err(SysError::from_i32)))
    }

    fn uses_default_poll(&self) -> bool {
        true
    }

    fn file_inner(&self) -> &FileInner {
        self.inner.exclusive_access()
    }
    fn stat(&self) -> Result<crate::fs::Kstat, SysError> {
        Ok(self.inode.as_deref().ok_or(SysError::ENOENT)?.getattr())
    }
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        self.inode.clone().ok_or(SysError::ENOENT)
    }
    fn readable(&self) -> bool {
        self.readable
    }
    fn writable(&self) -> bool {
        self.writable
    }
    
    fn size(&self) -> usize {
        self.inode().unwrap().getattr().st_size as usize
    }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_read(cx, buf)).await
    }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_write(cx, buf)).await
    }

    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.inode()?.cache_read_at(offset, buf).map_err(SysError::from_i32)
    }

    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.inode()?.cache_write_at(offset, buf).map_err(SysError::from_i32)
    }
}
