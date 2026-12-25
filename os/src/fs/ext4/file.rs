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

    // Try the same direct page operation on initial access, before the
    // caller creates a user slice. In particular two virtual aliases
    // of a shared file page must not become overlapping Rust slices.
    // Only resident, accessible pages qualify. Ordinary lookup handles
    // missing mappings, COW, an uncached file or an append.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn try_initial(&self, task: &crate::task::task::TaskControlBlock,
        fd: usize, addr: usize, len: usize, offset: Option<usize>, write: bool) -> Option<isize>
    {
        if len.wrapping_sub(1) >= PAGE_SIZE || !self.regular_io(write)
            || self.flags().contains(OpenFlags::O_APPEND) { return None; }
        let pos = offset.unwrap_or_else(|| self.pos());
        if pos > isize::MAX as usize - len { return None; }
        let vm = task.get_vm_space().lock();
        let ram = vm.resident_buffer(addr, len, !write)?;
        // SAFETY: the VM guard pins this exact user translation. The
        // caller keeps the descriptor table stable until completion.
        unsafe { self.ext4_inode.as_ref()?.resident_transfer(pos, ram, len, write)?; }
        if offset.is_none() { self.set_pos(pos + len); }
        self.remember_io(task, fd, addr, len, write, ram);
        Some(len as isize)
    }

    // Install only a one-slice buffer translation. All other syscalls,
    // faults, interrupts and handoffs leave this mode. The fd stays in
    // the table throughout, and each transfer rechecks the cache slot.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn arm_io(&self, task: &crate::task::task::TaskControlBlock,
        fd: usize, ptr: usize, len: usize, write: bool)
    {
        if !self.regular_io(write) || self.flags().contains(OpenFlags::O_APPEND) { return; }
        let Some(ram) = task.get_vm_space().lock().resident_buffer(ptr, len, !write)
            else { return; };
        self.remember_io(task, fd, ptr, len, write, ram);
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    fn remember_io(&self, task: &crate::task::task::TaskControlBlock,
        fd: usize, ptr: usize, len: usize, write: bool, ram: usize)
    {
        let hint = &mut task.get_trap_cx().repeat;
        hint.fd_or_signo = fd;
        hint.address = ptr;
        hint.extra = ram;
        hint.data[0] = len;
        hint.data[1] = write as usize;
        hint.data[2] = self.file_inner().offset.as_ptr() as usize;
        // Borrow from the very same descriptor that pins the offset.
        // The entry rejects every operation capable of dropping the fd.
        hint.data[3] = core::ptr::from_ref(self) as usize;
        hint.kind = hal::trap::Repeat::FILE_IO;
    }

    // Keep the descriptor and the *array mapping* across short readv
    // calls, never its mutable contents or the output translations.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn try_readv(&self, task: &crate::task::task::TaskControlBlock,
        fd: usize, iov: usize, count: usize) -> Option<isize>
    {
        if !(1..=2).contains(&count) || !self.regular_io(false) { return None; }
        let vm = task.get_vm_space().lock();
        let array = vm.resident_buffer(iov, count * size_of::<crate::syscall::fs::IoVec>(), false)?;
        // SAFETY: a readable single page covering both descriptors.
        let n = unsafe { self.readv_resident(&vm, array, count)? };
        self.remember_io(task, fd, iov, count, false, array);
        // Distinguish the vector array from a scalar user buffer. A
        // scalar read must never use this read-only translation.
        task.get_trap_cx().repeat.data[1] = 2;
        Some(n)
    }

    // Safety: the array translation must come from try_readv in this
    // uninterrupted UP slice, with exactly the original descriptor count.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) unsafe fn readv_resident(&self, vm: &crate::mm::vm::UserVmSpace,
        array: usize, count: usize) -> Option<isize>
    {
        use crate::syscall::fs::IoVec;
        let mut fragments = [(0, 0); 4];
        let mut used = 0;
        let mut remaining = PAGE_SIZE;
        for i in 0..count {
            // SAFETY: the checked array holds one or two IoVec values.
            // Copy every descriptor before the first output store.
            let v = unsafe { (array as *const IoVec).add(i).read_unaligned() };
            if v.len == 0 { continue; }
            remaining = remaining.checked_sub(v.len)?;
            let n = v.len.min(PAGE_SIZE - v.base % PAGE_SIZE);
            fragments[used] = (vm.resident_buffer(v.base, n, true)?, n);
            used += 1;
            if v.len != n {
                fragments[used] = (vm.resident_buffer(v.base + n, v.len - n, true)?, v.len - n);
                used += 1;
            }
        }
        let pos = self.pos();
        // SAFETY: all output pages are pinned, writable and already
        // dirty. No COW fault, I/O or allocation is needed in this call.
        let n = unsafe { self.ext4_inode.as_ref()?.resident_readv(pos, &fragments[..used])? };
        self.set_pos(pos + n);
        Some(n as isize)
    }

    // Safety: the direct-map translation and its length must come from
    // arm_io in this exact task's uninterrupted userspace slice.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) unsafe fn repeat_transfer(&self, ram: usize, len: usize, arg: usize, nr: usize)
        -> Option<isize>
    {
        let positioned = nr >= 67;
        let write = nr == 64 || nr == 68;
        let pos = if positioned { arg } else { self.pos() };
        if pos > isize::MAX as usize - len { return None; }
        let inode = self.ext4_inode.as_deref()?;
        unsafe { inode.resident_transfer(pos, ram, len, write)?; }
        if !positioned { self.set_pos(pos + len); }
        Some(len as isize)
    }

    /// Synchronous entry with IRQs masked on UP. The fd guard owns this
    /// description, including its shared offset, even across dup aliases.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn resident_op(&self, task: &crate::task::task::TaskControlBlock,
        addr: usize, len: usize, arg: usize, nr: usize) -> Option<isize>
    {
        use crate::syscall::SyscallId::*;
        let inode = self.ext4_inode.as_ref()?;
        if inode.inode_type() != InodeMode::FILE || self.flags().contains(OpenFlags::O_PATH) {
            return None;
        }
        if nr == SYSCALL_LSEEK as usize {
            let pos = match len {
                0 => addr,
                1 => self.pos().checked_add_signed(addr as isize)?,
                _ => return None,
            };
            if pos > isize::MAX as usize { return None; }
            self.set_pos(pos);
            return Some(pos as isize);
        }
        let write = nr == SYSCALL_WRITE as usize || nr == SYSCALL_PWRITE as usize;
        let positioned = nr == SYSCALL_PREAD as usize || nr == SYSCALL_PWRITE as usize;
        if len.wrapping_sub(1) >= PAGE_SIZE
            || if write { !self.writable || self.flags().contains(OpenFlags::O_APPEND) }
               else { !self.readable || !positioned && nr != SYSCALL_READ as usize }
        { return None; }
        let pos = if positioned { arg } else { self.pos() };
        if pos > isize::MAX as usize - len { return None; }
        let vm = task.get_vm_space().lock();
        let ram = vm.resident_buffer(addr, len, !write)?;
        // SAFETY: resident_buffer validated a single direct-mapped page.
        // The VM guard remains live until the transfer is complete.
        unsafe { inode.resident_transfer(pos, ram, len, write)?; }
        if !positioned { self.set_pos(pos + len); }
        Some(len as isize)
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

use crate::fs::vfs::file::{ImmediateIo, PollIo, StreamTarget};

impl Ext4File {
    // The open description already pins this concrete inode for its
    // lifetime. A miss should not clone the same Arc and retry the index.
    #[inline]
    fn read_cached(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        if let Some(ext4) = self.ext4_inode.as_deref() {
            return ext4.read_cached(offset, buf).map_err(SysError::from_i32);
        }
        self.inode()?.cache_read_at(offset, buf).map_err(SysError::from_i32)
    }

    #[inline]
    fn write_cached(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        if let Some(ext4) = self.ext4_inode.as_deref() {
            return ext4.write_cached(offset, buf).map_err(SysError::from_i32);
        }
        self.inode()?.cache_write_at(offset, buf).map_err(SysError::from_i32)
    }
}

impl ImmediateIo for Ext4File {
    fn read_now(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        let pos = self.pos();
        let size = self.read_cached(pos, buf)?;
        self.set_pos(pos + size);
        Ok(size)
    }

    fn write_now(&self, buf: &[u8]) -> Result<usize, SysError> {
        if self.flags().contains(OpenFlags::O_APPEND) {
            self.set_pos(self.size());
        }
        let pos = self.pos();
        let size = self.write_cached(pos, buf)?;
        self.set_pos(pos + size);
        Ok(size)
    }
}

#[async_trait]
impl File for Ext4File {
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }
    #[inline]
    fn checked_stream(&self, write: bool) -> Result<StreamTarget<'_>, SysError> {
        if !self.allows_stream(write) { return Err(SysError::EBADF); }
        Ok(StreamTarget::Immediate(self))
    }


    fn sync_read_at(&self, offset: usize, buf: &mut [u8]) -> Option<Result<usize, SysError>> {
        Some(self.read_cached(offset, buf))
    }

    fn sync_write_at(&self, offset: usize, buf: &[u8]) -> Option<Result<usize, SysError>> {
        Some(self.write_cached(offset, buf))
    }

    fn uses_default_poll(&self) -> bool {
        true
    }

    fn file_inner(&self) -> &FileInner {
        self.inner.exclusive_access()
    }
    fn borrowed_stat_inode(&self) -> Option<&dyn Inode> {
        self.ext4_inode.as_deref().map(|inode| inode as &dyn Inode)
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
        if let Some(inode) = self.ext4_inode.as_deref() {
            return inode.visible_size();
        }
        self.inode.as_deref().unwrap().getattr().st_size as usize
    }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        self.read_now(buf)
    }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        self.write_now(buf)
    }

    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.read_cached(offset, buf)
    }

    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.write_cached(offset, buf)
    }
}
