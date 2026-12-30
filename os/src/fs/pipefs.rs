// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! pipe file system
//! adapt from phoenix

use core::task::{Poll, Waker};

use alloc::{vec::Vec, string::ToString, sync::Arc};
use alloc::boxed::Box;
use async_trait::async_trait;

use crate::{fs::StatxTimestamp, sync::mutex::SpinLock, syscall::{io::EPollEvents, SysError}, utils::{get_waker, page_stream::PageStream}};

use super::{vfs::{file::PollEvents, inode::InodeMode, Dentry, DentryInner, File, FileInner, Inode, InodeInner}, Kstat, OpenFlags, Xstat, XstatMask};



pub struct PipeInode {
    inner: InodeInner,
    pipe_meta: SpinLock<PipeMeta>
}

// One reader and one writer is the common case. Poll/select and blocking
// operations may share an endpoint, so an obsolete registration must not
// consume the only notification for a live waiter.
#[derive(Default)]
struct PipeWaiters {
    first: Option<Waker>,
    more: Vec<Waker>,
}

impl PipeWaiters {
    #[inline]
    fn register(&mut self, waker: &Waker) {
        match &self.first {
            None => self.first = Some(waker.clone()),
            Some(first) if first.will_wake(waker) => {}
            Some(_) => self.register_extra(waker),
        }
    }

    #[inline(never)]
    fn register_extra(&mut self, waker: &Waker) {
        if !self.more.iter().any(|w| w.will_wake(waker)) {
            self.more.push(waker.clone());
        }
    }

    #[inline(never)]
    fn wake(self) {
        if let Some(waker) = self.first {
            waker.wake();
        }
        for waker in self.more {
            waker.wake();
        }
    }
}

type PipeGuard<'a> = crate::sync::mutex::spin_mutex::MutexGuard<
    'a, PipeMeta, crate::sync::mutex::Spin,
>;

#[cfg(not(feature = "smp"))]
#[repr(align(8))]
struct PipeWord([u8; 8]);

pub struct PipeMeta {
    is_write_closed: bool,
    is_read_closed: bool,
    ring_buffer: PageStream,
    // The first word for an already waiting reader can live beside its
    // notification. While occupied, the page/byte FIFO is always empty.
    #[cfg(not(feature = "smp"))]
    word: PipeWord,
    #[cfg(not(feature = "smp"))]
    word_len: usize,
    #[cfg(not(feature = "smp"))]
    shifted: crate::utils::page_stream::ShiftedRead,
    read_waker: PipeWaiters,
    write_waker: PipeWaiters,
}

impl PipeMeta {
    #[inline]
    fn empty(&self) -> bool {
        #[cfg(not(feature = "smp"))]
        if self.word_len != 0 { return false; }
        self.ring_buffer.is_empty()
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn flush_word(&mut self) {
        // The initial byte FIFO holds at least one word whenever this
        // slot can be used. Appending or splitting cannot need a grow.
        let n = self.word_len;
        assert_eq!(self.ring_buffer.write_atomic(&self.word.0[..n]), n);
        self.word_len = 0;
    }

    #[inline(never)]
    fn read_stream(&mut self, buf: &mut [u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        {
            if self.word_len != 0 { self.flush_word(); }
            self.shifted.clear();
        }
        self.ring_buffer.read(buf)
    }

    #[inline(never)]
    fn write_stream(&mut self, buf: &[u8]) -> usize {
        #[cfg(not(feature = "smp"))]
        if self.word_len != 0 { self.flush_word(); }
        if buf.len() <= crate::config::PAGE_SIZE {
            self.ring_buffer.write_atomic(buf)
        } else {
            self.ring_buffer.write(buf)
        }
    }
}

impl PipeInode {
    pub fn new(len: usize) -> Arc<Self> {
        let inner = InodeInner::new(None, InodeMode::FIFO, len);
        let pipe_meta = SpinLock::new(PipeMeta {
            is_write_closed: false,
            is_read_closed: false,
            ring_buffer: PageStream::new(len, 4096),
            #[cfg(not(feature = "smp"))]
            word: PipeWord([0; 8]),
            #[cfg(not(feature = "smp"))]
            word_len: 0,
            #[cfg(not(feature = "smp"))]
            shifted: Default::default(),
            read_waker: PipeWaiters::default(),
            write_waker: PipeWaiters::default(),
        });
        Arc::new(Self { inner, pipe_meta })
    }
}

impl Inode for PipeInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn getattr(&self) -> Kstat {
        let inner = self.inode_inner();
        Kstat {
            st_dev: 0,
            st_ino: inner.ino as u64,
            st_mode: inner.mode().bits() as _,
            st_nlink: inner.nlink() as u32,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            _pad0: 0,
            st_size: inner.size() as _,
            _pad1: 0,
            st_blksize: 0,
            st_blocks: 0,
            st_atime_sec: inner.atime().tv_sec as _,
            st_atime_nsec: inner.atime().tv_nsec as _,
            st_mtime_sec: inner.mtime().tv_sec as _,
            st_mtime_nsec: inner.mtime().tv_nsec as _,
            st_ctime_sec: inner.ctime().tv_sec as _,
            st_ctime_nsec: inner.ctime().tv_nsec as _,
        }
    }

    fn getxattr(&self, mask: XstatMask) -> Xstat {
        const SUPPORTED_MASK: XstatMask = XstatMask::from_bits_truncate({
            XstatMask::STATX_BLOCKS.bits |
            XstatMask::STATX_ATIME.bits |
            XstatMask::STATX_CTIME.bits |
            XstatMask::STATX_MTIME.bits |
            XstatMask::STATX_NLINK.bits |
            XstatMask::STATX_MODE.bits |
            XstatMask::STATX_SIZE.bits |
            XstatMask::STATX_INO.bits
        });
        let mask = mask & SUPPORTED_MASK;
        let inner = self.inode_inner();
        Xstat {
            stx_mask: mask.bits,
            stx_blksize: 0,
            stx_attributes: 0,
            stx_nlink: inner.nlink() as u32,
            stx_uid: 0,
            stx_gid: 0,
            stx_mode: inner.mode().bits() as _,
            stx_ino: inner.ino as u64,
            stx_size: inner.size() as _,
            stx_blocks: 0,
            stx_attributes_mask: 0,
            stx_atime: StatxTimestamp {
                tv_sec: inner.atime().tv_sec as _,
                tv_nsec: inner.atime().tv_nsec as _,
            },
            stx_btime: StatxTimestamp {
                tv_sec: 0,
                tv_nsec: 0,
            },
            stx_ctime: StatxTimestamp {
                tv_sec: inner.ctime().tv_sec as _,
                tv_nsec: inner.ctime().tv_nsec as _,
            },
            stx_mtime: StatxTimestamp {
                tv_sec: inner.mtime().tv_sec as _,
                tv_nsec: inner.mtime().tv_nsec as _,
            },
            stx_rdev_major: 0,
            stx_rdev_minor: 0,
            stx_dev_major: 0,
            stx_dev_minor: 0,
            stx_mnt_id: 0,
            stx_dio_mem_align: 0,
            std_dio_offset_align: 0,
            stx_subvol: 0,
            stx_atomic_write_unit_min: 0,
            stx_atomic_write_unit_max: 0,
            stx_atomic_write_segments_max: 0,
            stx_dio_read_offset_align: 0,
        }
    }
}

pub struct PipeFile {
    // The checked_stream caller holds the open description. Keep a typed
    // handle available for a sleeping reader, without retaining a strong
    // self-reference or reconstructing an Arc from a borrowed address.
    #[cfg(not(feature = "smp"))]
    owner: alloc::sync::Weak<Self>,
    pipe: Arc<PipeInode>,
    operate: bool,
    inner: FileInner,
}

impl PipeFile {
    // Validate and protect the source before publishing pages. The usual
    // byte path handles short/unaligned buffers and blocked operations.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn transfer_pages(&self, vm: &mut crate::mm::UserVmSpace, addr: usize,
        len: usize, write: bool) -> Option<usize>
    {
        if write == self.operate { return None; }
        let mut meta = self.pipe.pipe_meta.lock();
        if meta.word_len != 0 || (write && meta.is_read_closed) { return None; }
        let n = if addr % crate::config::PAGE_SIZE != 0 {
            if write || meta.is_write_closed { return None; }
            let PipeMeta { ring_buffer, shifted, .. } = &mut *meta;
            ring_buffer.read_shifted(vm, addr, len, shifted)?
        } else {
            meta.ring_buffer.transfer(vm, addr, len, write)?
        };
        let peer = if write { &mut meta.read_waker } else { &mut meta.write_waker };
        if peer.more.is_empty() {
            let first = peer.first.take();
            drop(meta);
            if let Some(waker) = first {
                waker.wake();
            }
        } else {
            let wake = core::mem::take(peer);
            drop(meta);
            wake.wake();
        }
        Some(n)
    }

    // No destination write is needed to park on an empty FIFO. Avoid
    // forcing COW for a previously protected receive range before data
    // even arrives. The wake path must revalidate all coordinates.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn wait_shifted(&self, vm: &crate::mm::UserVmSpace, addr: usize,
        len: usize, waker: &Waker) -> bool {
        let mut meta = self.pipe.pipe_meta.lock();
        if !self.operate || !meta.empty() || meta.is_write_closed
            || self.flags().contains(OpenFlags::O_NONBLOCK)
            || !meta.shifted.matches_dst(vm, addr, len) {
            return false;
        }
        meta.read_waker.register(waker);
        true
    }

    fn new(dentry: Arc<dyn Dentry>, is_reader: bool, pipe: Arc<PipeInode>) -> Arc<Self> {
        let inner = FileInner {
            offset: 0.into(),
            dentry: dentry,
            flags: crate::fs::vfs::file::FileFlags::new(OpenFlags::empty()),
        };
        #[cfg(not(feature = "smp"))]
        return Arc::new_cyclic(|owner| Self {
            owner: owner.clone(),
            pipe,
            operate: is_reader,
            inner,
        });
        #[cfg(feature = "smp")]
        Arc::new(Self { pipe, operate: is_reader, inner })
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn pin_reader(&self) -> Result<Arc<Self>, SysError> {
        debug_assert!(self.operate);
        self.owner.upgrade().ok_or(SysError::EIO)
    }
}

use crate::fs::vfs::file::PollIo;

impl PollIo for PipeFile {
    fn poll_read(&self, cx: &mut core::task::Context<'_>, buf: &mut [u8]) -> core::task::Poll<Result<usize, SysError>> {
        if !self.operate {
            return Poll::Ready(Err(SysError::EBADF));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        self.read_bytes(cx.waker(), buf)
    }

    fn poll_write(&self, cx: &mut core::task::Context<'_>, buf: &[u8]) -> core::task::Poll<Result<usize, SysError>> {
        if self.operate {
            return Poll::Ready(Err(SysError::EBADF));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        self.write_bytes(cx.waker(), buf)
    }
}

impl PipeFile {
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn retry_read(&self, task: &crate::task::task::TaskControlBlock,
        waker: &Waker, raw: crate::mm::UserSliceRaw<u8>) -> Poll<Result<usize, SysError>>
    {
        // The FIFO can already contain a word for this waiter. Keep
        // page transfer, shift accounting, and long copies out of the
        // ordinary small read wake path. Validate the *whole* original
        // destination before consuming anything, including on EOF.
        let (_, len) = raw.range();
        if len <= 8 {
            let mut vm = task.get_vm_space().lock();
            // The reader may now have a different VM or a protected
            // destination. Revalidate even a single word on every wake.
            let dst = raw.recheck_write(&mut vm).ok_or(SysError::EFAULT)?;
            drop(vm);
            // In the one-waiter case consume the word directly. Do not
            // repeat the initial wait/EOF checks or construct a waiter.
            let mut meta = self.pipe.pipe_meta.lock();
            let n = meta.word_len;
            if n == len && n != 0 && meta.write_waker.first.is_none() {
                Self::take_word(&mut meta, dst.to_mut(), n);
                return Poll::Ready(Ok(n));
            }
            return self.read_locked(meta, waker, dst.to_mut());
        }
        self.retry_large(task, waker, raw)
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn retry_large(&self, task: &crate::task::task::TaskControlBlock,
        waker: &Waker, raw: crate::mm::UserSliceRaw<u8>) -> Poll<Result<usize, SysError>>
    {
        use crate::config::PAGE_SIZE;
        use hal::constant::{Constant, ConstantsHal};
        let (addr, len) = raw.range();
        let space = task.get_vm_space();
        let mut vm = space.lock();
        if len >= 4 * PAGE_SIZE && len % PAGE_SIZE == 0
            && addr < Constant::USER_ADDR_SPACE.end && len <= Constant::USER_ADDR_SPACE.end - addr
            && Arc::strong_count(space) == 1
        {
            if let Some(n) = self.transfer_pages(&mut vm, addr, len, false) {
                return Poll::Ready(Ok(n));
            }
        }
        let dst = raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
        drop(vm);
        self.read_bytes(waker, dst.to_mut())
    }

    // PollIo checks direction and length for async callers. Scalar syscalls
    // already checked both at dispatch. Never retain the user slice, and
    // clone the actual task waker only when the operation has to wait.
    #[inline(always)]
    pub(crate) fn read_bytes(&self, waker: &Waker, buf: &mut [u8]) -> Poll<Result<usize, SysError>> {
        debug_assert!(self.operate && !buf.is_empty());
        self.read_locked(self.pipe.pipe_meta.lock(), waker, buf)
    }

    #[inline(always)]
    fn read_locked(&self, mut meta: PipeGuard<'_>, waker: &Waker,
        buf: &mut [u8]) -> Poll<Result<usize, SysError>>
    {
        #[cfg(not(feature = "smp"))]
        if meta.word_len != 0 {
            let n = meta.word_len;
            if n <= buf.len() && meta.write_waker.first.is_none() {
                Self::take_word(&mut meta, buf, n);
                return Poll::Ready(Ok(n));
            }
            return Self::read_ready(meta, buf);
        }
        if !meta.ring_buffer.is_empty() {
            return Self::read_ready(meta, buf);
        }
        if meta.is_write_closed {
            return Poll::Ready(Ok(0));
        }
        if self.flags().contains(OpenFlags::O_NONBLOCK) {
            return Poll::Ready(Err(SysError::EAGAIN));
        }
        meta.read_waker.register(waker);
        Poll::Pending
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn take_word(meta: &mut PipeMeta, buf: &mut [u8], n: usize) {
        Self::copy_word(&mut buf[..n], &meta.word.0[..n]);
        meta.word_len = 0;
    }

    // Use exact-width accesses only when both endpoints allow them.
    // The general copy also handles odd sizes and misaligned pointers.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn copy_word(dst: &mut [u8], src: &[u8]) {
        assert_eq!(dst.len(), src.len());
        let align = dst.as_ptr() as usize | src.as_ptr() as usize;
        // SAFETY: both disjoint byte slices have exactly the width of
        // the integer being copied. These branches check both alignments.
        unsafe {
            match src.len() {
                1 => dst[0] = src[0],
                2 if align & 1 == 0 => dst.as_mut_ptr().cast::<u16>().write(src.as_ptr().cast::<u16>().read()),
                4 if align & 3 == 0 => dst.as_mut_ptr().cast::<u32>().write(src.as_ptr().cast::<u32>().read()),
                8 if align & 7 == 0 => dst.as_mut_ptr().cast::<u64>().write(src.as_ptr().cast::<u64>().read()),
                _ => dst.copy_from_slice(src),
            }
        }
    }

    #[inline(never)]
    fn read_ready(mut meta: PipeGuard<'_>, buf: &mut [u8]) -> Poll<Result<usize, SysError>> {
        let n = meta.read_stream(buf);
        if meta.write_waker.first.is_some() {
            let waiters = core::mem::take(&mut meta.write_waker);
            drop(meta);
            waiters.wake();
        }
        Poll::Ready(Ok(n))
    }

    // Only publish into an empty pipe with a single waiting reader.
    // A blocked or shared writer must use the normal FIFO protocol.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn send_word(&self, bytes: &[u8]) -> bool {
        let meta = self.pipe.pipe_meta.lock();
        if meta.is_read_closed || !self.can_pass_word(&meta, bytes.len()) { return false; }
        Self::publish_word(meta, bytes);
        true
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn can_pass_word(&self, meta: &PipeMeta, n: usize) -> bool {
        n <= 8 && meta.read_waker.first.is_some() && meta.read_waker.more.is_empty()
            && meta.empty() && self.pipe.inner.size() > 8
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn publish_word(mut meta: PipeGuard<'_>, bytes: &[u8]) {
        meta.shifted.clear();
        Self::copy_word(&mut meta.word.0[..bytes.len()], bytes);
        meta.word_len = bytes.len();
        let w = meta.read_waker.first.take().unwrap();
        drop(meta);
        w.wake();
    }

    #[inline(always)]
    pub(crate) fn write_bytes(&self, waker: &Waker, buf: &[u8]) -> Poll<Result<usize, SysError>> {
        debug_assert!(!self.operate && !buf.is_empty());
        let meta = self.pipe.pipe_meta.lock();
        if meta.is_read_closed {
            return Poll::Ready(Err(SysError::EPIPE));
        }
        // Publish before waking. Only the one-reader case can transfer
        // its waker without building and dropping a waiter list.
        #[cfg(not(feature = "smp"))]
        if self.can_pass_word(&meta, buf.len()) {
            Self::publish_word(meta, buf);
            return Poll::Ready(Ok(buf.len()));
        }
        self.write_fifo(meta, waker, buf)
    }

    #[inline(never)]
    fn write_fifo(&self, mut meta: PipeGuard<'_>, waker: &Waker, buf: &[u8])
        -> Poll<Result<usize, SysError>>
    {
        let n = meta.write_stream(buf);
        if n == 0 {
            if self.flags().contains(OpenFlags::O_NONBLOCK) {
                return Poll::Ready(Err(SysError::EAGAIN));
            }
            meta.write_waker.register(waker);
            return Poll::Pending;
        }
        if meta.read_waker.first.is_some() {
            let waiters = core::mem::take(&mut meta.read_waker);
            drop(meta);
            waiters.wake();
        }
        Poll::Ready(Ok(n))
    }
}

#[async_trait]
impl File for PipeFile {
    fn poll_io(&self) -> Option<&dyn PollIo> { Some(self) }

    #[cfg(not(feature = "smp"))]
    #[inline]
    fn short_pipe(&self, write: bool) -> Option<&Self> {
        (write != self.operate && !self.inner.flags.load().contains(OpenFlags::O_PATH)).then_some(self)
    }

    #[inline]
    fn checked_stream(&self, write: bool) -> Result<super::vfs::file::StreamTarget<'_>, SysError> {
        if write == self.operate || self.inner.flags.load().contains(OpenFlags::O_PATH) {
            return Err(SysError::EBADF);
        }
        Ok(super::vfs::file::StreamTarget::Pipe(self))
    }

    fn file_inner(&self) ->  &FileInner {
        &self.inner
    }

    fn readable(&self) -> bool {
        self.operate
    }

    fn writable(&self) -> bool {
        !self.operate
    }

    /// override the inode, some test will need pipe inode
    fn inode(&self) -> Result<Arc<dyn Inode>, SysError> {
        Ok(self.pipe.clone())
    }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_read(cx, buf)).await
    }

    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        core::future::poll_fn(|cx| self.poll_write(cx, buf)).await
    }

    async fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> Result<usize, SysError> {
        Err(SysError::ESPIPE)
    }

    async fn write_at(&self, _offset: usize, _buf: &[u8]) -> Result<usize, SysError> {
        Err(SysError::ESPIPE)
    }

    async fn base_poll(&self, events: PollEvents) -> PollEvents {
        let waker = get_waker().await;
        self.poll_now(&waker, events).unwrap_or_else(PollEvents::empty)
    }

    fn poll_now(&self, waker: &Waker, events: PollEvents) -> Option<PollEvents> {
        let mut meta = self.pipe.pipe_meta.lock();
        let mut ready = PollEvents::empty();
        if self.operate {
            if meta.is_write_closed {
                ready |= PollEvents::HUP;
            }
            if events.contains(PollEvents::IN) && !meta.empty() {
                ready |= PollEvents::IN;
            }
            if ready.is_empty() {
                meta.read_waker.register(waker);
            }
        } else {
            if meta.is_read_closed {
                ready |= PollEvents::ERR;
            }
            if events.contains(PollEvents::OUT) && !meta.ring_buffer.is_full() {
                ready |= PollEvents::OUT;
            }
            if ready.is_empty() {
                meta.write_waker.register(waker);
            }
        }
        Some(ready)
    }
}

impl Drop for PipeFile {
    fn drop(&mut self) {
        let mut meta = self.pipe.pipe_meta.lock();
        #[cfg(not(feature = "smp"))]
        let old = core::mem::take(&mut meta.shifted);
        let wake = if self.operate {
            meta.is_read_closed = true;
            core::mem::take(&mut meta.write_waker)
        } else {
            meta.is_write_closed = true;
            core::mem::take(&mut meta.read_waker)
        };
        drop(meta);
        #[cfg(not(feature = "smp"))]
        drop(old);
        wake.wake();
    }
}

pub struct PipeDentry {
    inner: DentryInner
}

impl PipeDentry {
    pub fn new() -> Arc<Self> {
        let inner = DentryInner::new("", None);
        Arc::new(Self {inner})
    }
}

unsafe impl Sync for PipeDentry {}
unsafe impl Send for PipeDentry {}

impl Dentry for PipeDentry {
    fn dentry_inner(&self) -> &DentryInner {
        &self.inner
    }

    fn new(
            &self,
            _name: &str,
            _parent: Option<Arc<dyn Dentry>>,
        ) -> Arc<dyn Dentry> {
        panic!("cannot create a pipe in this way");
    }
}

/// global function to create a pipe and return the reader and writer file
pub fn make_pipe(capacity: usize) -> (Arc<dyn File>, Arc<dyn File>) {
    let pipe = PipeInode::new(capacity);
    let pipe_read_dentry = PipeDentry::new();
    pipe_read_dentry.set_inode(pipe.clone());
    let pipe_write_dentry = PipeDentry::new();
    pipe_write_dentry.set_inode(pipe.clone());
    let read_file = PipeFile::new(pipe_read_dentry,true, pipe.clone());
    let write_file = PipeFile::new(pipe_write_dentry, false, pipe);
    (read_file, write_file)
}