// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! file system support for Task

use alloc::{sync::Arc, vec::Vec};
use fatfs::info;
use log::warn;

use crate::{fs::{devfs::tty::TTY, vfs::{Dentry, File}, OpenFlags, Stdin}, syscall::{misc::RLimit, SysError}, task::current_task};

use super::task::TaskControlBlock;

#[derive(Clone)]
/// the fd table
pub struct FdTable {
    /// the inner table
    pub fd_table: Vec<Option<FdInfo>>,
    // All slots below this bound are occupied. alloc_fd does not
    // reserve a slot: advance only once put_file publishes it.
    first_free: usize,
    // Positive hints only. A zero falls back to checking the actual file.
    default_poll: [u64; MAX_FDS / 64],
    /// resource limit: max fds
    pub rlimit: RLimit,
}

/// Max file descriptors counts
pub const MAX_FDS: usize = 1024;

impl FdTable {
    /// new and init fd table
    pub fn new() -> Self {
        let mut table: Vec<Option<FdInfo>> = Vec::new();
        // 0 -> stdin (todo: use TTY instead of Stdin, now TTY is not support for loop reading)
        //let stdin = Arc::new(Stdin);
        let tty_file = TTY.get().unwrap().clone();
        let stdin = tty_file.clone();
        //stdin.set_flags(OpenFlags::empty());
        // 1 -> stdout
        let stdout = tty_file.clone();
        //stdout.set_flags(OpenFlags::O_WRONLY);
        // 2 -> stderr
        let stderr = tty_file.clone();
        //stderr.set_flags(OpenFlags::O_WRONLY);
        table.push(Some(FdInfo { file: stdin, flags: FdFlags::empty() }));
        table.push(Some(FdInfo { file: stdout, flags: FdFlags::empty() }));
        table.push(Some(FdInfo { file: stderr, flags: FdFlags::empty() }));
        
        Self { 
            first_free: table.len(),
            fd_table: table,
            default_poll: [0; MAX_FDS / 64],
            rlimit: RLimit { rlim_cur: MAX_FDS, rlim_max: MAX_FDS }
        }
    }
    /// allocate a new fd for the task
    /// will not expend the fd table
    pub fn alloc_fd(&mut self) -> Result<usize, SysError> {
        while self.first_free < self.fd_table.len() {
            if self.fd_table[self.first_free].is_none() { return Ok(self.first_free); }
            self.first_free += 1;
        }
        if self.first_free >= self.rlimit.rlim_max { return Err(SysError::EMFILE); }
        self.fd_table.push(None);
        Ok(self.first_free)
    }
    /// allocate a new fd greater or equal to given bound
    /// expend the table if the max fd is not enough
    pub fn alloc_fd_from(&mut self, bound: usize) -> Result<usize, SysError> {
        if bound <= self.first_free { return self.alloc_fd(); }
        if bound > self.rlimit.rlim_max {
            return Err(SysError::EMFILE)
        }

        if self.fd_table.len() <= bound {
            // expand the fd table
            self.fd_table.resize(bound + 1, None);
        }
        if let Some(fd) = (bound..self.fd_table.len()).find(|fd| self.fd_table[*fd].is_none()) {
            Ok(fd)
        } else if self.fd_table.len() < self.rlimit.rlim_max {
            // no space, append to end
            self.fd_table.push(None);
            Ok(self.fd_table.len() - 1)
        } else {
            return Err(SysError::EMFILE)
        }
    }
    /// get the fd_info using fd
    pub fn get_fd_info(&self, fd: usize) -> Result<FdInfo, SysError> {
        if fd >= self.fd_table.len() {
            log::warn!("[get_fd_info_1] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        }
        if let Some(fdinfo) = self.fd_table[fd].clone() {
            return Ok(fdinfo)
        } else {
            log::warn!("[get_fd_info_2] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        }
    }
    /// get the mut fd_info using fd
    pub fn get_mut_fd_info(&mut self, fd: usize) -> Result<&mut FdInfo, SysError> {
        if fd >= self.fd_table.len() {
            log::warn!("[get_mut_fd_info_1] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        }
        self.fd_table[fd].as_mut().ok_or_else(||{
            log::warn!("[get_mut_fd_info_2] fd {} is not valid",fd);
            SysError::EBADF
        })
    }
    /// Borrow a descriptor without cloning the Arc (zero atomic RMW on fast sync I/O).
    #[inline]
    pub fn get_file_ref(&self, fd: usize) -> Result<&Arc<dyn File>, SysError> {
        self.fd_table.get(fd)
            .and_then(Option::as_ref)
            .map(|info| &info.file)
            .ok_or(SysError::EBADF)
    }
    #[inline]
    pub fn get_readable_file_ref(&self, fd: usize) -> Result<&Arc<dyn File>, SysError> {
        let file = self.get_file_ref(fd)?;
        if !file.allows_stream(false) {
            return Err(SysError::EBADF);
        }
        Ok(file)
    }
    #[inline]
    pub fn get_writable_file_ref(&self, fd: usize) -> Result<&Arc<dyn File>, SysError> {
        let file = self.get_file_ref(fd)?;
        if !file.allows_stream(true) {
            return Err(SysError::EBADF);
        }
        Ok(file)
    }
    /// get the file using fd
    /// error if not found
    pub fn get_file(&self, fd: usize) -> Result<Arc<dyn File>, SysError> {
        self.fd_table.get(fd)
            .and_then(Option::as_ref)
            .map(|info| info.file.clone())
            .ok_or(SysError::EBADF)
    }
    /// Resolve a descriptor for reading before touching user buffers or file state.
    pub fn get_readable_file(&self, fd: usize) -> Result<Arc<dyn File>, SysError> {
        let file = self.get_file(fd)?;
        if !file.allows_stream(false) {
            return Err(SysError::EBADF);
        }
        Ok(file)
    }

    /// Resolve a descriptor for writing before touching user buffers or file state.
    pub fn get_writable_file(&self, fd: usize) -> Result<Arc<dyn File>, SysError> {
        let file = self.get_file(fd)?;
        if !file.allows_stream(true) {
            return Err(SysError::EBADF);
        }
        Ok(file)
    }

    pub fn default_poll_word(&self, index: usize) -> u64 {
        self.default_poll[index]
    }

    #[inline]
    pub fn default_poll_byte(&self, byte: usize) -> u8 {
        (self.default_poll[byte / 8] >> (8 * (byte % 8))) as u8
    }

    pub fn take_file(&mut self, fd: usize) -> Option<FdInfo> {
        let info = self.fd_table.get_mut(fd)?.take()?;
        self.mark_free(fd);
        Some(info)
    }

    /// Update allocation and poll metadata after removing a descriptor.
    #[inline(always)]
    pub(crate) fn mark_free(&mut self, fd: usize) {
        debug_assert!(self.fd_table[fd].is_none());
        self.first_free = self.first_free.min(fd);
        if fd < MAX_FDS {
            self.default_poll[fd / 64] &= !(1 << (fd % 64));
        }
    }

    pub fn clear(&mut self) {
        self.default_poll.fill(0);
        self.first_free = 0;
        self.fd_table.clear();
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn vacant_tmp_fd(&self) -> Option<usize> {
        let fd = self.first_free;
        if fd >= self.rlimit.rlim_cur || fd >= self.rlimit.rlim_max { return None; }
        self.fd_table.get(fd)?.is_none().then_some(fd)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn install_tmp(&mut self, flags: FdFlags,
        create: impl FnOnce() -> Option<Arc<crate::fs::tmpfs::file::TmpFile>>) -> Option<isize>
    {
        // Check capacity before publishing a child. The closure cannot
        // reenter the table. A miss leaves the slot and poll mask alone.
        let fd = self.first_free;
        let slot = self.fd_table.get_mut(fd)?;
        if slot.is_some() { return None; }
        let file = create()?;
        debug_assert!(file.uses_default_poll());
        if fd < MAX_FDS {
            self.default_poll[fd / 64] |= 1 << (fd % 64);
        }
        *slot = Some(FdInfo { file, flags });
        self.first_free += 1;
        Some(fd as isize)
    }

    // Fresh opens always target an empty slot. Publish a file and its
    // poll bit with one lookup, retaining put_file for replacements.
    #[inline]
    pub(crate) fn install(&mut self, info: FdInfo) -> Result<usize, SysError> {
        // Reuse the first hole without re-indexing the vector after a
        // possible growth. Only the cold path can allocate or scan.
        let fd = self.first_free;
        if let Some(slot @ None) = self.fd_table.get_mut(fd) {
            if fd < MAX_FDS {
                let mask = 1 << (fd % 64);
                let word = &mut self.default_poll[fd / 64];
                if info.file.uses_default_poll() { *word |= mask; } else { *word &= !mask; }
            }
            *slot = Some(info);
            self.first_free += 1;
            return Ok(fd);
        }
        self.install_after_scan(info)
    }

    #[inline(never)]
    fn install_after_scan(&mut self, info: FdInfo) -> Result<usize, SysError> {
        let fd = self.alloc_fd()?;
        debug_assert!(self.fd_table[fd].is_none());
        self.put_file(fd, info)?;
        Ok(fd)
    }

    /// put the file into given fd slot
    pub fn put_file(&mut self, fd: usize, fd_info: FdInfo) -> Result<(), SysError> {
        if fd >= self.fd_table.len() {
            log::warn!("[put_file] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        }
        if fd < MAX_FDS {
            let bit = 1 << (fd % 64);
            let byte = &mut self.default_poll[fd / 64];
            if fd_info.file.uses_default_poll() {
                *byte |= bit;
            } else {
                *byte &= !bit;
            }
        }
        self.fd_table[fd] = Some(fd_info);
        if self.first_free == fd { self.first_free += 1; }
        Ok(())
    }
    /// clear the slot using given fd
    pub fn remove(&mut self, fd: usize) -> Result<(), SysError> {
        if fd >= self.fd_table.len() {
            log::warn!("[fs::remove_1] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        } else if self.fd_table[fd].is_none() {
            log::warn!("[fs::remove_2] fd {} is not valid",fd);
            return Err(SysError::EBADF);
        } else {
            self.take_file(fd);
            Ok(())
        } 
    }
    /// dup fd in file table with bound, return new fd
    /// new fd will use the given flags
    pub fn dup_with_bound(&mut self, old_fd: usize, bound: usize, flags: FdFlags) -> Result<usize, SysError> {
        log::debug!("dup with bound: old fd {}, bound {}", old_fd, bound);
        let file = self.get_file(old_fd)?;
        let fd_info = FdInfo {file, flags};
        let new_fd = self.alloc_fd_from(bound)?;
        self.put_file(new_fd, fd_info)?;
        assert!(new_fd >= bound);
        Ok(new_fd)
    }
    /// dup fd
    /// new fd will have empty flags
    /// no bound
    pub fn dup_no_flag(&mut self, old_fd: usize) -> Result<usize, SysError> {
        let file = self.get_file(old_fd)?;
        let fd_info = FdInfo {file, flags: FdFlags::empty()};
        let new_fd = self.alloc_fd_from(0)?;
        self.put_file(new_fd, fd_info)?;
        Ok(new_fd)
    }
    /// call by dup3
    /// new fd will use the given flags
    pub fn dup3(&mut self, old_fd: usize, new_fd: usize, flags: FdFlags) -> Result<usize, SysError> {
        let file = self.get_file(old_fd)?;
        if new_fd >= self.rlimit.rlim_cur {
            return Err(SysError::EBADF);
        }
        if self.fd_table.len() <= new_fd {
            let new_len = new_fd + 1;
            self.fd_table.try_reserve(new_len - self.fd_table.len()).map_err(|_| SysError::ENOMEM)?;
            self.fd_table.resize(new_len, None);
        }
        self.put_file(new_fd, FdInfo {file, flags})?;
        Ok(new_fd)
    }
    /// call by dup3
    /// new fd will use the old fd's flag
    pub fn dup3_with_flags(&mut self, old_fd: usize, new_fd: usize) -> Result<usize, SysError> {
        let fd_info = self.get_fd_info(old_fd)?;
        if self.fd_table.len() <= new_fd {
            self.fd_table.resize(new_fd.checked_add(1).ok_or(SysError::EMFILE)?, None);
        }
        self.put_file(new_fd, fd_info)?;
        Ok(new_fd)
    }
    /// get rlimit
    pub fn rlimit(&self) -> RLimit {
        self.rlimit
    }
    /// set rlimit
    pub fn set_rlimit(&mut self, rlimit: RLimit) {
        self.rlimit = rlimit;
        if rlimit.rlim_max <= self.fd_table.len() {
            warn!("[Fd table]: set limit smaller than table size, truncate");
            self.fd_table.truncate(rlimit.rlim_max);
            self.first_free = self.first_free.min(self.fd_table.len());
            let n = rlimit.rlim_max.min(MAX_FDS);
            self.default_poll[n.div_ceil(64)..].fill(0);
            if n % 64 != 0 { self.default_poll[n / 64] &= (1 << (n % 64)) - 1; }
        }
    }
    /// handle close-on-exec flag
    pub fn do_close_on_exec(&mut self) {
        for (index, fd_info) in self.fd_table.iter_mut().enumerate() {
            if let Some(fd) = fd_info {
                if fd.flags.contains(FdFlags::CLOEXEC){
                    // let socket_file = &fd.file.clone().downcast_arc::<crate::net::socket::Socket>().unwrap_or_else(|_| {
                    //     panic!("Failed to downcast to socket::Socket")});
                    // log::info!("[do_close_on_exec]: file {:?} close on exec", socket_file.sk_type);
                    if index < MAX_FDS {
                        self.default_poll[index / 64] &= !(1 << (index % 64));
                    }
                    self.first_free = self.first_free.min(index);
                    *fd_info = None;
                }
            }
        }
    }
}


#[derive(Clone)]
/// fd info
pub struct FdInfo {
    /// the file it points to
    pub file: Arc<dyn File>,
    /// fd flags
    pub flags: FdFlags,
}

impl FdInfo {
    ///
    pub fn flags(&self) -> FdFlags {
        self.flags
    }
    ///
    pub fn set_flags(&mut self, flags: FdFlags) {
        self.flags = flags
    }
}

bitflags::bitflags! {
    /// Defined in <bits/fcntl-linux.h>.
    pub struct FdFlags: u8 {
        ///
        const CLOEXEC = 1;
    }
}

impl From<OpenFlags> for FdFlags {
    fn from(value: OpenFlags) -> Self {
        if value.contains(OpenFlags::O_CLOEXEC) {
            FdFlags::CLOEXEC
        } else {
            FdFlags::empty()
        }
    }
}


/// for file system
impl TaskControlBlock {
    /// get the current working dir
    pub fn cwd(&self) -> Arc<dyn Dentry> {
        self.fs.cwd.lock().clone()
    } 
    /// change the current working dir
    pub fn set_cwd(&self, dentry: Arc<dyn Dentry>) {
        log::debug!("switching task {}'s cwd to {}", self.gettid(), dentry.path());
        *self.fs.cwd.lock() = dentry;
    }
    
    
}