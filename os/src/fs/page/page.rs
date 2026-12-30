// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! Page for page cache

use core::{cmp, sync::atomic::{AtomicBool, AtomicUsize, Ordering}};

use alloc::{alloc::Global, sync::{Arc, Weak}};
use hal::{addr::{PhysPageNum, RangePPNHal}, allocator::{FrameAllocatorHal, FrameAllocatorTrackerExt}, constant::{Constant, ConstantsHal}, util::smart_point::StrongArc};

use crate::{fs::vfs::Inode, mm::{allocator::{frames_alloc, FrameAllocator}, FrameTracker}, sync::mutex::SpinNoIrqLock};

pub struct Page {
    /// page frame state or attribute
    pub is_dirty: AtomicBool,
    // A hint about the actual bytes, independent of writeback state.
    // 0 unknown, 1 verified all zero, 2 contains data. UP only.
    #[cfg(not(feature = "smp"))]
    pub(super) contents: core::sync::atomic::AtomicU8,
    /// offset in a file (if is owned by file)
    pub index: usize, 
    /// the physical frame it owns
    pub frame: StrongArc<FrameTracker>,
}

unsafe impl Send for Page {}
unsafe impl Sync for Page {}

pub const PAGE_SIZE: usize = Constant::PAGE_SIZE;
impl Page {
    #[inline(always)]
    fn forget_contents(&self) {
        #[cfg(not(feature = "smp"))]
        self.contents.store(0, Ordering::Relaxed);
    }

    // Only called for complete, locked tmpfs pages. A writable alias
    // can change bytes without a write syscall. Never scan or trust a
    // page with another frame owner. frame() revokes before each export.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn all_zero(&self) -> bool {
        if self.frame.get_owners() != 1 { return false; }
        match self.contents.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let zero = self.get_slice::<u64>().iter().all(|&w| w == 0);
                self.contents.store(if zero { 1 } else { 2 }, Ordering::Relaxed);
                zero
            }
        }
    }

    /// create a Page by allocating a frame
    pub fn new(index: usize) -> Arc<Self> {
        Self::try_new(index).expect("[Page]: allocating page failed")
    }

    pub fn try_new(index: usize) -> Option<Arc<Self>> {
        let frame = FrameAllocator.alloc_tracker(1)?;
        // clean up the page with 64B unrolled zeroing
        crate::utils::fast_zero(frame.range_ppn.get_slice_mut::<u8>());
        Some(Arc::new(Self {
            #[cfg(not(feature = "smp"))]
            contents: core::sync::atomic::AtomicU8::new(0),
            is_dirty: AtomicBool::new(false), // need more flags
            index,
            frame: StrongArc::new(frame),
        }))
    }

    /// Allocate a page without zeroing; caller MUST initialize all unwritten regions.
    pub fn try_new_uninit(index: usize) -> Option<Arc<Self>> {
        let frame = FrameAllocator.alloc_tracker(1)?;
        Some(Self::from_frame(index, frame))
    }

    pub(crate) fn zero_tail(&self, from: usize) {
        self.forget_contents();
        crate::utils::fast_zero(&mut self.frame.range_ppn.get_slice_mut::<u8>()[from..]);
    }

    pub(crate) fn try_from_write(index: usize, within: usize, src: &[u8]) -> Option<Arc<Self>> {
        let page = Self::try_new_uninit(index)?;
        let bytes = page.frame.range_ppn.get_slice_mut::<u8>();
        let end = within + src.len();
        crate::utils::fast_zero(&mut bytes[..within]);
        crate::utils::fast_copy(&mut bytes[within..end], src);
        crate::utils::fast_zero(&mut bytes[end..]);
        page.set_dirty();
        Some(page)
    }

    pub(crate) fn from_frame(index: usize, frame: FrameTracker) -> Arc<Self> {
        Arc::new(Self {
            #[cfg(not(feature = "smp"))]
            contents: core::sync::atomic::AtomicU8::new(0),
            is_dirty: AtomicBool::new(false),
            index,
            frame: StrongArc::new(frame),
        })
    }
    /// return the mutable slice of the raw data the page points to
    pub fn get_slice_mut<T>(&mut self) -> &mut [T] {
        self.forget_contents();
        self.frame.range_ppn.get_slice_mut::<T>()
    }
    /// return the immutable slice of the raw data the page points to
    pub fn get_slice<T>(&self) -> &[T] {
        self.frame.range_ppn.get_slice::<T>()
    }
    /// return the physical page number of this page
    pub fn ppn(&self) -> PhysPageNum {
        self.frame.range_ppn.start
    }
    /// return the physical frame
    pub fn frame(&self) -> StrongArc<FrameTracker> {
        self.forget_contents();
        self.frame.clone()
    }
    // The cache has already delimited each fragment. Only the ordinary
    // slice bounds check is needed, including for a partial last page.
    #[inline(always)]
    pub(super) fn read_fragment(&self, offset: usize, dst: &mut [u8]) {
        let data = self.frame.range_ppn.get_slice::<u8>();
        crate::utils::fast_copy(dst, &data[offset..offset + dst.len()]);
    }

    #[inline(always)]
    pub(super) fn write_fragment(&self, offset: usize, src: &[u8]) {
        let data = self.frame.range_ppn.get_slice_mut::<u8>();
        crate::utils::fast_copy(&mut data[offset..offset + src.len()], src);
        self.set_dirty();
    }

    /// this only will only be call when user try to write cached page
    /// so page should be set dirty and wait for Inode to flush itself
    /// as the page dont hold any info about the inode
    pub fn write_at(&self, offset: usize, buf: &[u8]) -> usize {
        self.forget_contents();
        assert!(offset < PAGE_SIZE);
        let write_size = cmp::min(PAGE_SIZE - offset, buf.len());
        let page_slice = self.frame.range_ppn.get_slice_mut::<u8>();
        crate::utils::fast_copy(&mut page_slice[offset..offset + write_size], &buf[..write_size]);
        write_size
    }
    /// read out the page at a specific offset
    pub fn read_at(&self, offset: usize, buf: &mut [u8]) -> usize {
        assert!(offset < PAGE_SIZE);
        let read_size = cmp::min(PAGE_SIZE - offset, buf.len());
        let page_slice = self.frame.range_ppn.get_slice::<u8>();
        crate::utils::fast_copy(&mut buf[..read_size], &page_slice[offset..offset + read_size]);
        read_size
    }
    /// read from given Inode and the offset in Inode
    /// we assert that the offset should be page-aligned
    /// load the inode data into the page
    pub fn read_from(&mut self, inode: Arc<dyn Inode>, offset: usize) -> usize {
        self.forget_contents();
        assert!(offset % PAGE_SIZE == 0);
        let page_slice = self.frame.range_ppn.get_slice_mut::<u8>();
        let read_size = inode.read_at(offset, page_slice).expect("inode read failed");
        read_size
    }
    /// write to given Inode and the offset in Inode
    /// we assert that the offset should be page-aligned
    /// should only write back if Page is dirty
    pub fn write_back(&self, inode: Arc<dyn Inode>, offset: usize) -> usize {
        assert!(offset % PAGE_SIZE == 0);
        assert!(self.is_dirty() == true);
        let page_slice = self.frame.range_ppn.get_slice::<u8>();
        let write_size = inode.write_at(offset, page_slice).expect("inode write failed");
        // no need to care about the EOF, write_at will handle this
        write_size
    }
    /// set the page dirty
    pub fn set_dirty(&self) {
        self.forget_contents();
        self.is_dirty.store(true, Ordering::Release);
    }
    /// set the page clean
    pub fn set_clean(&self) {
        self.is_dirty.store(false, Ordering::Release);
    }
    /// is the page dirty
    pub fn is_dirty(&self) -> bool {
        self.is_dirty.load(Ordering::Acquire)
    }
}