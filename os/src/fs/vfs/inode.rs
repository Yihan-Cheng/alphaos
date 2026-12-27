// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! VFS Inode

use core::{ops::Range, sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering}};

use alloc::{string::String, sync::{Arc, Weak}, vec::Vec};
use downcast_rs::{impl_downcast, Downcast, DowncastSync};

use super::SuperBlock;
use crate::{fs::{page::{cache::PageCache, page::Page}, Xstat, XstatMask}, generate_atomic_accessors, generate_lock_accessors, generate_with_methods, sync::mutex::SpinLock, syscall::{SysError, SysResult}, timer::{clock::{CLOCK_DEVIATION, CLOCK_MONOTONIC, CLOCK_REALTIME}, ffi::TimeSpec, get_coarse_time_duration, get_current_time, get_current_time_duration}};
use crate::fs::Kstat;

/// the base Inode of all file system
pub struct InodeInner {
    /// inode number
    pub ino: usize,
    /// super block that owned it
    pub super_block: Option<Weak<dyn SuperBlock>>,
    /// size of the file in bytes
    pub size: AtomicUsize,
    /// link count
    pub nlink: AtomicUsize,
    /// owner
    pub uid: AtomicU32,
    /// group
    pub gid: AtomicU32,
    /// mode of inode
    pub mode: AtomicU32,
    /// last access time
    pub atime: SpinLock<TimeSpec>,
    /// last modification time
    pub mtime: SpinLock<TimeSpec>,
    #[allow(unused)]
    /// last state change time(todo: support state change)
    pub ctime: SpinLock<TimeSpec>,
}

// Reuse only the conversion of exactly the same coarse tick. A clock
// adjustment invalidates the hit even if there has been no timer interrupt.
#[inline]
pub(crate) fn filesystem_time() -> TimeSpec {
    let offset = unsafe { CLOCK_DEVIATION[CLOCK_REALTIME] };
    #[cfg(not(feature = "smp"))]
    {
        use crate::timer::get_coarse_time_ticks;
        use core::time::Duration;
        static LAST: SpinLock<Option<(usize, Duration, TimeSpec)>> = SpinLock::new(None);
        let tick = get_coarse_time_ticks();
        let mut last = LAST.lock();
        if let Some((old, delta, stamp)) = *last {
            if old == tick && delta == offset { return stamp; }
        }
        let stamp = (offset + get_coarse_time_duration()).into();
        if get_coarse_time_ticks() == tick { *last = Some((tick, offset, stamp)); }
        stamp
    }
    #[cfg(feature = "smp")]
    { (offset + get_coarse_time_duration()).into() }
}

// Timestamps use the same coarse tick as the ordinary path. On UP
// during a series of resident operations no IRQ, clock adjustment or
// other syscall can run without revoking the cache in trap_return.
#[cfg(not(feature = "smp"))]
#[inline(always)]
pub(crate) fn resident_time(data: &mut [usize; 16]) -> TimeSpec {
    if data[8] == 0 {
        let ts = filesystem_time();
        data[9] = ts.tv_sec;
        data[10] = ts.tv_nsec;
        data[8] = 1;
        ts
    } else {
        TimeSpec { tv_sec: data[9], tv_nsec: data[10] }
    }
}

impl InodeInner {
    // All references to the old inode have gone. Keep the allocation and
    // its weak mount only on an exact identity match. Reinitialize even
    // fields normally unchanged for a new file owned by the same process.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn reset_regular(&mut self, mount: &Arc<dyn SuperBlock>, mode: InodeMode,
        uid: u32, gid: u32, stamp: TimeSpec)
    {
        if !self.super_block.as_ref().is_some_and(|old| core::ptr::addr_eq(old.as_ptr(), Arc::as_ptr(mount))) {
            self.super_block = Some(Arc::downgrade(mount));
        }
        self.ino = inode_alloc();
        *self.size.get_mut() = 0;
        *self.nlink.get_mut() = 1;
        *self.uid.get_mut() = uid;
        *self.gid.get_mut() = gid;
        *self.mode.get_mut() = mode.bits();
        *self.atime.get_mut() = stamp;
        *self.mtime.get_mut() = stamp;
        *self.ctime.get_mut() = stamp;
    }

    /// create a inner using super block
    pub fn new(super_block: Option<Weak<dyn SuperBlock>>, mode: InodeMode, size: usize) -> Self {
        let ts = filesystem_time();
        Self {
            ino: inode_alloc(),
            super_block: super_block,
            size: AtomicUsize::new(size),
            nlink: AtomicUsize::new(1),
            uid: AtomicU32::new(0),
            gid: AtomicU32::new(0),
            mode: AtomicU32::new(mode.bits()),
            atime: SpinLock::new(ts),
            mtime: SpinLock::new(ts),
            ctime: SpinLock::new(ts),
        }
    }
    /// lock-free mode getter
    #[inline]
    pub fn mode(&self) -> InodeMode {
        InodeMode::from_bits_truncate(self.mode.load(Ordering::Relaxed))
    }
    /// lock-free mode setter
    #[inline]
    pub fn set_mode(&self, mode: InodeMode) {
        self.mode.store(mode.bits(), Ordering::Relaxed);
    }
    /// update access time
    pub fn update_atime(&self) {
        let ts = filesystem_time();
        self.set_atime(ts);
    }
    /// update modified time
    pub fn update_mtime(&self) {
        let ts = filesystem_time();
        self.set_mtime(ts);
    }
    generate_atomic_accessors!(
        uid: u32,
        gid: u32,
        size: usize,
        nlink: usize
    );
    generate_lock_accessors!(
        atime: TimeSpec,
        mtime: TimeSpec,
        ctime: TimeSpec
    );
}

/// Inode trait for all file system to implement
pub trait Inode: DowncastSync {
    /// May a TmpFile issue synchronous stream I/O on this inode while
    /// borrowing the descriptor table? Opt in only for non-reentrant I/O.
    fn supports_borrowed_stream(&self) -> bool { false }

    /// Borrow the cached tmpfs implementation for synchronous I/O.
    fn as_tmp(&self) -> Option<&crate::fs::tmpfs::inode::TmpInode> { None }

    /// return inner
    fn inode_inner(&self) -> &InodeInner {
        todo!()
    }
    fn magic_link(&self) -> Option<Arc<dyn super::Dentry>> {
        None
    }
    #[inline(always)]
    fn check_write_mount(&self) -> Result<(), SysError> {
        let read_only = self.inode_inner().super_block.as_ref().and_then(Weak::upgrade)
            .is_some_and(|sb| sb.inner().mount_flags().contains(super::fstype::MountFlags::MS_RDONLY));
        if read_only { Err(SysError::EROFS) } else { Ok(()) }
    }

    /// return Inode type
    fn inode_type(&self) -> InodeMode {
        self.inode_inner().mode().get_type()
    }
    /// use name to lookup under the current inode
    fn lookup(&self, _name: &str) -> Option<Arc<dyn Inode>> {
        todo!()
    }
    /// list all files/dir/symlink under current inode
    fn ls(&self) -> Vec<String> {
        todo!()
    }
    /// read at given offset in direct IO
    /// the Inode should make sure stop reading when at EOF itself
    fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> Result<usize, i32> {
        Ok(0)
    }
    /// write at given offset in direct IO
    /// the Inode should make sure stop writing when at EOF itself
    fn write_at(&self, _offset: usize, _buf: &[u8]) -> Result<usize, i32> {
        Ok(0)
    }
    /// Synchronize cached file data to its backing device when supported.
    fn sync(&self) -> Result<(), SysError> {
        Err(SysError::EOPNOTSUPP)
    }

    /// get the page cache it owned
    fn cache(&self) -> Option<Arc<PageCache>> {
        None
    }
    /// get a page at given offset
    /// if the page already in cache, just return the cache
    /// if the page is not in cache, need to load the page into cache
    /// if the offset is out of bound, return None 
    fn read_page_at(self: Arc<Self>, _offset: usize) -> Option<Arc<Page>> {
        todo!()
    }
    /// read at given offset, allowing page caching
    fn cache_read_at(self: Arc<Self>, _offset: usize, _buf: &mut [u8]) -> Result<usize, i32> {
        todo!()
    }
    /// write at given offset, allowing page caching
    fn cache_write_at(self: Arc<Self>, _offset: usize, _buf: &[u8]) -> Result<usize, i32> {
        todo!()
    }
    /// create inode under current inode
    fn create(&self, _name: &str, _mode: InodeMode) -> Result<Arc<dyn Inode>, SysError> {
        todo!()
    }
    /// resize the current inode
    fn truncate(&self, _size: usize) -> Result<usize, SysError> {
        todo!()
    }
    /// get attributes of a file
    fn getattr(&self) -> Kstat {
        todo!()
    }
    /// get extra attributes of a file
    fn getxattr(&self, _mask: XstatMask) -> Xstat {
        todo!()
    }
    /// create a symlink of this inode and return the symlink inode
    /// create a inode in link path [link_path]--->[target_path]
    fn symlink(&self, _target_path: &str, _link_path: &str) -> Result<Arc<dyn Inode>, SysError> {
        todo!()
    }
    /// create a hard link using this inode path and the target path
    fn link(&self, _target: &str) -> Result<usize, SysError> {
        todo!()
    }
    /// read out the path from the symlink
    fn readlink(&self) -> Result<String, SysError> {
        todo!()
    }
    /// called by the unlink system call
    fn unlink(&self) -> Result<usize, i32> {
        todo!()
    }
    /// prevent removing target inode
    fn is_unlinkable(&self) -> Result<(), SysError> {
        Ok(())
    }
    fn support_splice(&self) -> Result<(), SysError> {
        Ok(())
    }
    /// remove inode current inode
    fn remove(&self, _name: &str, _mode: InodeMode) -> Result<usize, i32> {
        todo!()
    }
    /// rename inode from current path to dst path
    /// return the new inode
    fn rename(&self, _target: &str, _new_inode: Option<Arc<dyn Inode>>) -> Result<(), SysError> {
        Err(SysError::EINVAL)
    }
    /// Called after the backend has successfully removed the name.
    fn on_unlinked(&self) {
        // do nothing
    }
}

impl dyn Inode {
    pub fn access(&self) -> Result<(), SysError> {
        // TODO: add owner check
        self.inode_inner().update_atime();
        Ok(())
    }

    pub fn modified(&self) -> Result<(), SysError> {
        self.check_write_mount()?;
        self.inode_inner().update_atime();
        self.inode_inner().update_mtime();
        Ok(())
    }
}

impl_downcast!(sync Inode);

static INODE_NUMBER: AtomicUsize = AtomicUsize::new(0);

fn inode_alloc() -> usize {
    INODE_NUMBER.fetch_add(1, Ordering::Relaxed)
}

bitflags::bitflags! {
    /// Inode mode(use in kstat)
    pub struct InodeMode: u32 {
        /// Type.
        const TYPE_MASK = 0o170000;
        /// FIFO.
        const FIFO  = 0o010000;
        /// Character device.
        const CHAR  = 0o020000;
        /// Directory
        const DIR   = 0o040000;
        /// Block device
        const BLOCK = 0o060000;
        /// Regular file.
        const FILE  = 0o100000;
        /// Symbolic link.
        const LINK  = 0o120000;
        /// Socket
        const SOCKET = 0o140000;

        /// Set-user-ID on execution.
        const SET_UID = 0o4000;
        /// Set-group-ID on execution.
        const SET_GID = 0o2000;
        /// sticky bit
        const STICKY = 0o1000;
        /// Read, write, execute/search by owner.
        const OWNER_MASK = 0o700;
        /// Read permission, owner.
        const OWNER_READ = 0o400;
        /// Write permission, owner.
        const OWNER_WRITE = 0o200;
        /// Execute/search permission, owner.
        const OWNER_EXEC = 0o100;

        /// Read, write, execute/search by group.
        const GROUP_MASK = 0o70;
        /// Read permission, group.
        const GROUP_READ = 0o40;
        /// Write permission, group.
        const GROUP_WRITE = 0o20;
        /// Execute/search permission, group.
        const GROUP_EXEC = 0o10;

        /// Read, write, execute/search by others.
        const OTHER_MASK = 0o7;
        /// Read permission, others.
        const OTHER_READ = 0o4;
        /// Write permission, others.
        const OTHER_WRITE = 0o2;
        /// Execute/search permission, others.
        const OTHER_EXEC = 0o1;
    }
}

impl InodeMode {
    pub fn is_dir(&self) -> bool {
        self.contains(InodeMode::DIR)
    }

    pub fn is_dir_err(&self) -> Result<(), SysError> {
        if self.contains(InodeMode::DIR) {
            Err(SysError::EISDIR)
        } else {
            Ok(())
        }
    }

    pub fn is_pipe(&self) -> bool {
        self.contains(InodeMode::FIFO)
    }

    pub fn is_pipe_err(&self) -> Result<(), SysError> {
        if self.contains(InodeMode::FIFO) {
            Err(SysError::ESPIPE)
        } else {
            Ok(())
        }
    }

    pub fn is_link(&self) -> bool {
        self.contains(InodeMode::LINK)
    }

    pub fn is_link_err(&self) -> Result<(), SysError> {
        if self.contains(InodeMode::LINK) {
            Err(SysError::EINVAL)
        } else {
            Ok(())
        }
    }
}

bitflags! {
    pub struct DirentFileType: u8 {
        const DT_UNKNOWN = 0;
        const DT_FIFO = 1;
        const DT_CHR = 2;
        const DT_DIR = 4;
        const DT_BLK = 6;
        const DT_REG = 8;
        const DT_LNK = 10;
        const DT_SOCK = 12;
        const DT_WHT = 14;
    }
}

impl DirentFileType {
    pub fn from_inode_mode(mode: InodeMode) -> Self {
        let mode = mode.get_type();
        match mode {
            InodeMode::FIFO => Self::DT_FIFO,
            InodeMode::CHAR => Self::DT_CHR,
            InodeMode::DIR => Self::DT_DIR,
            InodeMode::BLOCK => Self::DT_BLK,
            InodeMode::FILE => Self::DT_REG,
            InodeMode::LINK => Self::DT_LNK,
            InodeMode::SOCKET => Self::DT_SOCK,
            _ => Self::DT_UNKNOWN,
        }
    }
}

