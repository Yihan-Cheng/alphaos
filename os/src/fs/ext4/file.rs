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
    // An open file retains its inode even if the name is replaced.
    inode: Arc<dyn Inode>,
    inner: UPSafeCell<FileInner>,
}

unsafe impl Send for Ext4File {}
unsafe impl Sync for Ext4File {}

fn cache_error(errno: i32) -> SysError {
    SysError::from_repr(errno.saturating_abs()).unwrap_or(SysError::EIO)
}

impl Ext4File {
    /// Construct an Ext4File from a dentry
    pub fn new(readable: bool, writable: bool, dentry: Arc<dyn Dentry>, inode: Arc<dyn Inode>) -> Self {
        Self {
            readable,
            writable,
            inode,
            inner: UPSafeCell::new(FileInner { 
                offset: AtomicUsize::new(0), 
                dentry, 
                flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::empty()),
            }),
        }
    }

    // Cache operations never suspend. None selects the shared file position,
    // while explicit offsets leave it alone even for an O_APPEND descriptor.
    pub(crate) fn read_cached(&self, offset: Option<usize>, buf: &mut [u8]) -> Result<usize, SysError> {
        let inode = self.inode.clone();
        let pos = offset.unwrap_or_else(|| self.pos());
        let size = inode.cache_read_at(pos, buf).map_err(cache_error)?;
        if offset.is_none() {
            self.set_pos(pos + size);
        }
        Ok(size)
    }

    pub(crate) fn write_cached(&self, offset: Option<usize>, buf: &[u8]) -> Result<usize, SysError> {
        let pos = offset.unwrap_or_else(|| {
            if self.flags().contains(OpenFlags::O_APPEND) {
                self.size()
            } else {
                self.pos()
            }
        });
        let inode = self.inode.clone();
        let size = inode.cache_write_at(pos, buf).map_err(cache_error)?;
        if offset.is_none() {
            self.set_pos(pos + size);
        }
        Ok(size)
    }

    /// Read all data inside a inode into vector
    pub fn read_all(&self) -> Vec<u8> {
        let inode = self.inode.clone();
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
        core::task::Poll::Ready(self.read_cached(None, buf))
    }

    fn poll_write(&self, _cx: &mut core::task::Context<'_>, buf: &[u8]) -> core::task::Poll<Result<usize, SysError>> {
        core::task::Poll::Ready(self.write_cached(None, buf))
    }
}

#[async_trait]
impl File for Ext4File {
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }

    fn uses_default_poll(&self) -> bool {
        true
    }

    fn file_inner(&self) -> &FileInner {
        self.inner.exclusive_access()
    }
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        Ok(self.inode.clone())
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
        self.read_cached(None, buf)
    }

    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        self.write_cached(None, buf)
    }

    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.read_cached(Some(offset), buf)
    }

    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.write_cached(Some(offset), buf)
    }
}
