// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! virtual file system file object

use core::{any::Any, sync::atomic::{AtomicUsize, Ordering}, task::Poll};


use crate::{fs::{page::page::PAGE_SIZE, vfs::{dentry::global_find_dentry, inode::InodeMode, DentryState}, OpenFlags}, sync::mutex::{spin_mutex::SpinMutex, SpinNoIrqLock}, syscall::{io::EPollEvents, SysError, SysResult}, utils::{abs_path_to_name, abs_path_to_parent}};
use async_trait::async_trait;

use alloc::{
    boxed::Box, sync::Arc, vec::Vec
};
use downcast_rs::{impl_downcast, Downcast, DowncastSync};
use log::info;
use hal::println;
use xmas_elf::reader::Reader;
use super::{Dentry, Inode, DCACHE};

/// Readers need one coherent snapshot. Serialize writers that also need
/// to update device state (e.g. the socket nonblocking mode).
pub struct FileFlags {
    bits: core::sync::atomic::AtomicI32,
    writer: SpinNoIrqLock<()>,
}

impl FileFlags {
    pub fn new(flags: OpenFlags) -> Self {
        Self {
            bits: core::sync::atomic::AtomicI32::new(flags.bits()),
            writer: SpinNoIrqLock::new(()),
        }
    }

    #[inline]
    pub fn load(&self) -> OpenFlags {
        OpenFlags::from_bits_truncate(self.bits.load(Ordering::Acquire))
    }

    pub fn update(&self, f: impl FnOnce(OpenFlags) -> OpenFlags) {
        let _guard = self.writer.lock();
        self.bits.store(f(self.load()).bits(), Ordering::Release);
    }
}

/// basic File object
pub struct FileInner {
    /// the dentry it points to
    pub dentry: Arc<dyn Dentry>,
    /// the current pos 
    pub offset: AtomicUsize,
    /// file flags
    pub flags: FileFlags,
}

bitflags! {
    // Defined in <bits/poll.h>.
    pub struct PollEvents: i16 {
        // Event types that can be polled for. These bits may be set in `events' to
        // indicate the interesting event types; they will appear in `revents' to
        // indicate the status of the file descriptor.
        /// There is data to read.
        const IN = 0x001;
        /// There is urgent data to read.
        const PRI = 0x002;
        ///  Writing now will not block.
        const OUT = 0x004;

        // Event types always implicitly polled for. These bits need not be set in
        // `events', but they will appear in `revents' to indicate the status of the
        // file descriptor.
        /// Error condition.
        const ERR = 0x008;
        /// Hang up.
        const HUP = 0x010;
        /// Invalid poll request.
        const INVAL = 0x020;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SeekFrom {
    /// set the offset to given index
    Start(u64),
    /// set the offset using current file size
    End(i64),
    /// set the offset using current pos
    Current(i64),
}

/// Stateless I/O operations. Pending operations retain only the caller's waker.
/// Stateful drivers continue to use their own boxed futures.
pub trait PollIo: Sync {
    fn poll_read(&self, cx: &mut core::task::Context<'_>, buf: &mut [u8]) -> Poll<Result<usize, SysError>>;
    fn poll_write(&self, cx: &mut core::task::Context<'_>, buf: &[u8]) -> Poll<Result<usize, SysError>>;
}

/// A stream which never needs to wait or subscribe to a wakeup. The same
/// operations also implement PollIo for callers using the asynchronous API.
pub trait ImmediateIo: Sync {
    fn read_now(&self, buf: &mut [u8]) -> Result<usize, SysError>;
    fn write_now(&self, buf: &[u8]) -> Result<usize, SysError>;
}

impl<T: ImmediateIo> PollIo for T {
    fn poll_read(&self, _: &mut core::task::Context<'_>, buf: &mut [u8]) -> Poll<Result<usize, SysError>> {
        Poll::Ready(self.read_now(buf))
    }

    fn poll_write(&self, _: &mut core::task::Context<'_>, buf: &[u8]) -> Poll<Result<usize, SysError>> {
        Poll::Ready(self.write_now(buf))
    }
}

/// Borrowed only for the initial operation while the descriptor is stable.
pub enum StreamTarget<'a> {
    Immediate(&'a dyn ImmediateIo),
    // Already validated and safe for an initial synchronous poll.
    Null(&'a crate::fs::devfs::null::NullFile),
    ZeroRead(&'a crate::fs::tmpfs::file::TmpFile, &'a crate::fs::devfs::zero::ZeroInode),
    /// Pipes can register the task's waker directly on the first poll.
    Pipe(&'a crate::fs::pipefs::PipeFile),
    Deferred(Option<&'a dyn PollIo>),
}

#[async_trait]
/// File trait
pub trait File: Send + Sync + DowncastSync {
    fn poll_io(&self) -> Option<&dyn PollIo> { None }
    /// An ordinary tmpfs description. The caller still checks the
    /// backing inode and open flags for the requested operation.
    #[cfg(not(feature = "smp"))]
    fn as_tmp_file(&self) -> Option<&crate::fs::tmpfs::file::TmpFile> { None }

    #[cfg(not(feature = "smp"))]
    fn unique_tmp_file(&mut self) -> Option<&mut crate::fs::tmpfs::file::TmpFile> { None }

    /// Narrow the owning reference before testing for exclusive access.
    /// This conversion alone never authorizes closing or recycling.
    #[cfg(not(feature = "smp"))]
    fn into_tmp_file(self: Arc<Self>) -> Option<Arc<crate::fs::tmpfs::file::TmpFile>> { None }
    #[cfg(not(feature = "smp"))]
    fn short_pipe(&self, _write: bool) -> Option<&crate::fs::pipefs::PipeFile> { None }

    /// Resolve the access check and the initial poll target in one dispatch.
    /// A missing target still requires the normal asynchronous operation.
    #[inline]
    fn checked_stream(&self, write: bool) -> Result<StreamTarget<'_>, SysError> {
        if !self.allows_stream(write) { return Err(SysError::EBADF); }
        Ok(StreamTarget::Deferred(self.poll_io()))
    }
    /// Optional synchronous pread/pwrite fast-path avoiding `async_trait` heap allocation.
    fn sync_read_at(&self, _offset: usize, _buf: &mut [u8]) -> Option<Result<usize, SysError>> { None }
    fn sync_write_at(&self, _offset: usize, _buf: &[u8]) -> Option<Result<usize, SysError>> { None }

    /// get basic File object
    fn file_inner(&self) -> &FileInner;
    /// If readable
    fn readable(&self) -> bool;
    /// If writable
    fn writable(&self) -> bool;
    /// Check both the descriptor kind and direction in one virtual call.
    #[inline]
    fn allows_stream(&self, write: bool) -> bool {
        !self.flags().contains(OpenFlags::O_PATH)
            && if write { self.writable() } else { self.readable() }
    }
    /// Read file, will adjust file offset
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError>;
    /// Write file, will adjust file offset
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError>;
    /// Read file, file offset will not change
    async fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> Result<usize, SysError> {
        Err(SysError::EINVAL)
    }
    /// Write file, file offset will not change
    async fn write_at(&self, _offset: usize, _buf: &[u8]) -> Result<usize, SysError> {
        Err(SysError::EINVAL)
    }
    /// get the dentry it points to
    fn dentry(&self) -> Option<Arc<dyn Dentry>> {
        Some(self.file_inner().dentry.clone())
    }
    /// quicker way to get the inode it points to
    /// notice that maybe unsafe!
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        Ok(self.dentry().ok_or(SysError::EINVAL)?.inode().ok_or(SysError::EINVAL)?)
    }
    /// The inode is stable under a borrow of the open description. Only
    /// non-reentrant implementations of getattr may opt into this route.
    fn borrowed_stat_inode(&self) -> Option<&dyn Inode> { None }
    /// Read attributes using the open description's own inode when available.
    fn stat(&self) -> Result<crate::fs::Kstat, SysError> {
        Ok(self.inode()?.getattr())
    }
    /// call by ioctl syscall
    fn ioctl(&self, _cmd: usize, _arg: usize) -> SysResult {
        Err(SysError::ENOTTY)
    }
    /// Inline readiness with the caller's waker, or defer to async base_poll.
    fn poll_now(&self, _waker: &core::task::Waker, _events: PollEvents) -> Option<PollEvents> {
        None
    }

    /// Snapshot for the first select/poll pass. A caller that needs to
    /// sleep must poll again with its wait future before suspending.
    fn poll_probe(&self, waker: &core::task::Waker, events: PollEvents) -> Option<PollEvents> {
        self.poll_now(waker, events)
    }

    /// Whether this file uses the default readiness without registering a waker.
    fn uses_default_poll(&self) -> bool {
        false
    }

    /// Poll readiness and register a waker when needed.
    async fn base_poll(&self, events: PollEvents) -> PollEvents {
        events & (PollEvents::IN | PollEvents::OUT)
    }
    // /// fake epoll, normal files are always ready
    // async fn epoll(&self, events: EPollEvents) -> EPollEvents {
    //     let mut ret = events;
    //     ret.remove_input();
    //     ret
    // }
    /// get the file flags
    fn flags(&self) -> OpenFlags {
        self.file_inner().flags.load()
    }
    /// set the file flags
    fn set_flags(&self, flags: OpenFlags) {
        self.file_inner().flags.update(|_| flags)
    }
    /// the file size 
    /// (this method should only be called when inode is a file)
    fn size(&self) -> usize {
        self.inode().unwrap().getattr().st_size as usize
    }
    /// get file current offset
    fn pos(&self) -> usize {
        self.file_inner().offset.load(Ordering::Relaxed)
    }
    /// set file current offset
    fn set_pos(&self, pos: usize) {
        self.file_inner().offset.store(pos, Ordering::Relaxed);
    }
    /// move the file position index (see lseek)
    /// allows the file offset to be set beyond the end of the
    /// file (but this does not change the size of the file).  If data is
    /// later written at this point, subsequent reads of the data in the
    /// gap (a "hole") return null bytes ('\0') until data is actually
    /// written into the gap.
    fn seek(&self, offset: SeekFrom) -> Result<usize, SysError> {
        let mut pos = self.pos();
        match offset {
            SeekFrom::Current(off) => {
                let new_pos = (pos as i64).checked_add(off).ok_or(SysError::EINVAL)?;
                if new_pos < 0 {
                    return Err(SysError::EINVAL);
                }
                pos = new_pos as usize;
            }
            SeekFrom::Start(off) => {
                pos = off as usize;
            }
            SeekFrom::End(off) => {
                let size = self.size();
                let new_pos = (size as i64).checked_add(off).ok_or(SysError::EINVAL)?;
                if new_pos < 0 {
                    return Err(SysError::EINVAL);
                }
                pos = new_pos as usize;
            }
        }
        self.set_pos(pos);
        Ok(pos)
    }
}

impl dyn File {
    /// Read all data inside a inode into vector
    pub async fn read_all(&self) -> Vec<u8> {
        let mut offset = 0usize;
        let mut buffer = [0u8; PAGE_SIZE];
        let mut v: Vec<u8> = Vec::new();
        loop {
            let len = self.read_at(offset, &mut buffer).await.expect("read all failed");
            if len == 0 {
                break;
            }
            offset += len;
            v.extend_from_slice(&buffer[..len]);
        }
        //info!("read total size: {}", v.len());
        v
    }
    // given the event and track the event async, returns the event if is ready
    pub async fn poll(&self, events: PollEvents) -> PollEvents {
        if self.uses_default_poll() {
            events & (PollEvents::IN | PollEvents::OUT)
        } else {
            let ready = core::future::poll_fn(|cx| {
                core::task::Poll::Ready(self.poll_now(cx.waker(), events))
            }).await;
            match ready {
                Some(result) => result,
                None => self.base_poll(events).await,
            }
        }
    }
    // translate base poll into epoll
    pub async fn epoll(&self, events: EPollEvents) -> EPollEvents {
        let mut in_event = PollEvents::empty();
        if events.contains(EPollEvents::EPOLLIN) {
            in_event |= PollEvents::IN;
        }
        if events.contains(EPollEvents::EPOLLOUT) {
            in_event |= PollEvents::OUT;
        }
        let revent = self.base_poll(in_event).await;
        let mut res = events;
        res.remove_input();
        if revent.contains(PollEvents::ERR) {
            res |= EPollEvents::EPOLLERR
        }
        res
    }
}


/// helper function: Open file in disk fs with flags
/// notice that ext4 file is a abstract
/// it can be reg_file, dir or anything...
/// @path: absolute path
pub fn open_file(path: &str, flags: OpenFlags) -> Option<Arc<dyn File>> {
    //info!("try to open file: {}", path);
    // get the root dentry and look up for the inode first
    let root_dentry = {
        let dcache = DCACHE.lock();
        Arc::clone(dcache.get("/").unwrap())
    };
    
    if flags.contains(OpenFlags::O_CREAT) {
        if let Some(dentry) = root_dentry.find(path).ok()? {
            // clear size
            let inode = dentry.inode().unwrap();
            inode.truncate(0).expect("Error when truncating inode");
            dentry.open(flags)
        } else {
            // create file (todo: now only support root create)
            let name = abs_path_to_name(&path).unwrap();
            let parent_path = abs_path_to_parent(&path).unwrap();
            let parent_dentry = root_dentry.find(&parent_path).ok()??;
            let inode = parent_dentry.inode().unwrap().create(&name, InodeMode::FILE).unwrap();
            let dentry = parent_dentry.new(&name, Some(parent_dentry.clone()));
            dentry.set_state(DentryState::USED);
            dentry.set_inode(inode);
            dentry.open(flags)
        }
    } else {
        if let Some(dentry) = root_dentry.find(path).ok()? {
            // get the dentry and it is valid (see dentry::find)
            let inode = dentry.inode().unwrap();
            if flags.contains(OpenFlags::O_TRUNC) {
                inode.truncate(0).expect("Error when truncating inode");
            }
            dentry.open(flags)
        } else {
            None
        }
        
    }
}

impl_downcast!(sync File);

/// helper function: List all files in the ext4 filesystem
pub fn list_apps() {
    let root_dentry = {
        let dcache = DCACHE.lock();
        Arc::clone(dcache.get("/").unwrap())
    };
    let root_inode = root_dentry.inode().unwrap();
    println!("/**** APPS ****");
    for app in root_inode.ls() {
        println!("{}", app);
    }
    println!("**************/");
}
