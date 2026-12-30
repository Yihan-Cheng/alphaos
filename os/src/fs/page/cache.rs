// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Design comparison: StarryX 3a3971c (file cache layers).
//! Page Cache
//! each inode will hold a page cache
//! (todos): 1. radix tree to manage the offset to page
//! 2. ahead read 

use core::{cmp, sync::atomic::{AtomicUsize, Ordering}};

use crate::{fs::vfs::Inode, sync::mutex::SpinRwLock};
use alloc::{collections::btree_map::BTreeMap, sync::{Arc, Weak}, vec::Vec};

use super::page::{Page, PAGE_SIZE};
#[cfg(not(feature = "smp"))]
use hal::{addr::RangePPNHal, constant::ConstantsHal};

// Only files with persistent backing may register for reclaim.
static DISK_CACHES: crate::sync::mutex::SpinNoIrqLock<Vec<Weak<PageCache>>> =
    crate::sync::mutex::SpinNoIrqLock::new(Vec::new());

pub fn reclaim_disk_cache_if_low() {
    // Leave room for private pages and tmpfs at exec. Reclaim only clean
    // disk pages in batches, scaling the thresholds down on small systems.
    let (total, free) = crate::mm::allocator::frame_counts();
    let target = (total / 4).min(32768);
    if free >= target * 3 / 4 {
        return;
    }
    let mut remaining = target - free;
    let mut caches = DISK_CACHES.lock();
    caches.retain(|entry| {
        let Some(cache) = entry.upgrade() else { return false; };
        if remaining != 0 {
            remaining -= cache.evict_clean_unmapped(remaining);
        }
        true
    });
}

/// Aggressively evict clean unmapped disk-backed page cache entries under OOM pressure.
pub fn reclaim_all_disk_cache() -> usize {
    let mut reclaimed = 0usize;
    let mut caches = DISK_CACHES.lock();
    caches.retain(|entry| {
        let Some(cache) = entry.upgrade() else { return false; };
        reclaimed += cache.evict_clean_unmapped(usize::MAX);
        true
    });
    reclaimed
}

const DIRECT_MAX_PAGES: usize = 4096; // 16 MiB direct O(1) index

#[cfg(not(feature = "smp"))]
use crate::utils::copy_resident;

pub struct PageCache {
    /// from file offset(should be page aligned)
    /// to the cached page
    pages: SpinRwLock<BTreeMap<usize, Arc<Page>>>,
    /// O(1) direct page index for offsets < 16 MiB (eliminates BTreeMap search on hot I/O)
    direct: SpinRwLock<Vec<Option<Arc<Page>>>>,
    /// the postion of EOF
    /// save it to prevent endless read
    /// notice that it may need to update when 
    /// cache write, as it may lead to expand the file
    end: AtomicUsize,
    // For UP snapshot files and sequential, unmetered tmpfs files. While true, the
    // direct array is the complete set of pages, all dirty. Publish
    // the ordered index once, before exposing the tree to any caller.
    #[cfg(not(feature = "smp"))]
    dense: core::sync::atomic::AtomicBool,
}

impl PageCache {
    /// create a new Page Cache
    pub fn new() -> Self {
        Self {
            pages: SpinRwLock::new(BTreeMap::new()),
            direct: SpinRwLock::new(Vec::new()),
            end: AtomicUsize::new(0usize),
            #[cfg(not(feature = "smp"))]
            dense: core::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn new_dense() -> Self {
        let mut cache = Self::new();
        *cache.dense.get_mut() = true;
        cache
    }

    // Before a promoted short extent becomes visible, its pages are
    // already ordered, dirty and gapless. No tree reader exists yet.
    pub(crate) fn push_initial(&self, offset: usize, page: Arc<Page>) {
        #[cfg(not(feature = "smp"))]
        if self.dense.load(Ordering::Relaxed) {
            let mut direct = self.direct.wlock();
            assert_eq!(offset, direct.len() * PAGE_SIZE);
            direct.push(Some(page));
            return;
        }
        self.insert_page(offset, page);
    }

    // Two checked writev fragments straddle EOF's last resident page.
    // The next frame is prepared before changing visible bytes. A miss
    // leaves both fragments to the normal, possibly short, write path.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn append_split(&self, pos: usize, left: &[u8], right: &[u8]) -> Option<usize> {
        let n = left.len().checked_add(right.len())?;
        let within = pos % PAGE_SIZE;
        let head = PAGE_SIZE - within;
        let idx = pos / PAGE_SIZE;
        if !self.dense.load(Ordering::Relaxed) || self.end() != pos
            || within == 0 || n <= head || n > PAGE_SIZE || idx + 1 >= DIRECT_MAX_PAGES
            || self.direct.rlock().len() != idx + 1
        { return None; }
        let next = Page::try_new_uninit((idx + 1) * PAGE_SIZE)?;
        let mut direct = self.direct.wlock();
        if !self.dense.load(Ordering::Relaxed) || self.end() != pos
            || direct.len() != idx + 1 || direct.try_reserve(1).is_err()
        { return None; }
        let old = direct[idx].as_ref()?;
        if old.frame.get_owners() != 1 { return None; }
        // The old frame has no user aliases. The new one is unpublished.
        // Copy in iovec order, then clear the uninitialized suffix.
        let a = &mut old.frame.range_ppn.get_slice_mut::<u8>()[within..];
        let b = next.frame.range_ppn.get_slice_mut::<u8>();
        use crate::utils::fast_copy;
        if left.len() >= head {
            let (front, back) = left.split_at(head);
            fast_copy(a, front);
            fast_copy(&mut b[..back.len()], back);
            fast_copy(&mut b[back.len()..n-head], right);
        } else {
            let (front, back) = right.split_at(head - left.len());
            fast_copy(&mut a[..left.len()], left);
            fast_copy(&mut a[left.len()..], front);
            fast_copy(&mut b[..back.len()], back);
        }
        crate::utils::fast_zero(&mut b[n-head..]);
        old.set_dirty();
        next.set_dirty();
        direct.push(Some(next));
        self.end.store(pos+n, Ordering::Release);
        Some(n)
    }

    #[inline]
    fn require_tree(&self) {
        #[cfg(not(feature = "smp"))]
        if self.dense.load(Ordering::Relaxed) { self.publish_tree(); }
    }

    // No tree references can exist until this one-way transition.
    // Preserve the exact Page and frame objects, including any aliases.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn publish_tree(&self) {
        let direct = self.direct.rlock();
        let mut tree = self.pages.wlock();
        debug_assert!(tree.is_empty());
        let mut tail = tree.upper_bound_mut::<usize>(core::ops::Bound::Unbounded);
        for (index, slot) in direct.iter().enumerate() {
            let page = slot.as_ref().expect("dense cache hole");
            tail.insert_before(index * PAGE_SIZE, page.clone()).unwrap();
        }
        self.dense.store(false, Ordering::Release);
    }

    #[inline]
    pub fn set_direct(&self, offset: usize, page: &Arc<Page>) {
        self.require_tree();
        let idx = offset / PAGE_SIZE;
        if idx < DIRECT_MAX_PAGES {
            let mut direct = self.direct.wlock();
            if idx >= direct.len() {
                direct.resize(idx + 1, None);
            }
            direct[idx] = Some(page.clone());
        }
    }

    /// Forget a punched or truncated part of the optional index before
    /// dropping its backing pages. Both indices follow direct -> pages.
    pub(crate) fn forget_direct(&self, start: usize, end: usize) {
        self.require_tree();
        let mut slots = self.direct.wlock();
        let hi = end.div_ceil(PAGE_SIZE).min(slots.len());
        let lo = (start / PAGE_SIZE).min(hi);
        if hi == slots.len() {
            slots.truncate(lo);
        } else {
            slots[lo..hi].fill(None);
        }
    }

    // Promote only an already resident, gapless run. The ordered index
    // remains authoritative. Missing slots, sparse high offsets and low
    // metadata headroom keep the tree path. Follow direct -> tree order.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn index_run(&self, offset: usize, end: usize) {
        let start = offset / PAGE_SIZE;
        let stop = end.div_ceil(PAGE_SIZE);
        if stop > DIRECT_MAX_PAGES || start >= stop { return; }
        let mut direct = self.direct.wlock();
        let old = direct.len();
        if start > old || stop <= old || !crate::mm::allocator::heap_allocator::metadata_headroom()
            || direct.try_reserve(stop - old).is_err() { return; }
        let tree = self.pages.rlock();
        for (&at, page) in tree.range(old * PAGE_SIZE..stop * PAGE_SIZE) {
            if at != direct.len() * PAGE_SIZE { break; }
            direct.push(Some(page.clone()));
        }
    }

    // This read guard pins the exact index through installation. The
    // callback must not allocate a page-table leaf or fetch a file page.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn with_indexed_run(&self, pos: usize, count: usize,
        use_pages: impl FnOnce(&[Option<Arc<Page>>]) -> usize) -> Option<usize>
    {
        let first = pos / PAGE_SIZE;
        let direct = self.direct.rlock();
        let run = direct.get(first..first + count)?;
        run.first()?.as_ref()?;
        Some(use_pages(run))
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn zero_span(&self, pos: usize, len: usize) -> bool {
        if pos & (PAGE_SIZE - 1) != 0 || len > self.end().saturating_sub(pos) { return false; }
        let first = pos / PAGE_SIZE;
        self.direct.rlock().get(first..first + len / PAGE_SIZE).is_some_and(|pages|
            pages.iter().all(|slot| slot.as_ref().is_some_and(|page| page.all_zero())))
    }

    // Only index a newly written page if doing so keeps the cache dense.
    // A sparse offset must not allocate a 16 MiB file's worth of pointers.
    // The tree is authoritative even if allocating the optional index fails.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn index_written(&self, offset: usize, page: Arc<Page>) {
        self.require_tree();
        let idx = offset / PAGE_SIZE;
        if idx >= DIRECT_MAX_PAGES { return; }
        let mut direct = self.direct.wlock();
        if idx < direct.len() {
            direct[idx] = Some(page);
        } else if idx == direct.len() && direct.try_reserve(1).is_ok() {
            direct.push(Some(page));
        }
    }

    #[inline]
    pub fn read_direct(&self, offset: usize, buf: &mut [u8]) -> Option<usize> {
        self.read_resident(offset, buf, true)
    }

    // Use the same EOF snapshot for the backing-store check and the copy.
    // A cache with a backing file may have only a prefix resident.
    #[inline]
    pub(crate) fn read_resident(&self, offset: usize, buf: &mut [u8], cache_only: bool) -> Option<usize> {
        if buf.is_empty() {
            return Some(0);
        }
        let end = self.end.load(Ordering::Acquire);
        let avail = end.saturating_sub(offset);
        if !cache_only && buf.len() > avail { return None; }
        if avail == 0 {
            return Some(0);
        }
        let to_read = cmp::min(buf.len(), avail);
        let first_idx = offset / PAGE_SIZE;
        let mut within = offset & (PAGE_SIZE - 1);
        let direct = self.direct.rlock();
        if to_read <= PAGE_SIZE - within {
            let page = direct.get(first_idx)?.as_ref()?;
            page.read_fragment(within, &mut buf[..to_read]);
            return Some(to_read);
        }
        // Verify the whole request before mutating the destination.
        let last_idx = (offset + to_read - 1) / PAGE_SIZE;
        let pages = direct.get(first_idx..=last_idx)?;
        if pages.iter().any(Option::is_none) { return None; }
        let mut copied = 0;
        for page in pages {
            let page = page.as_ref().unwrap();
            let remaining = &mut buf[copied..to_read];
            if within == 0 && remaining.len() >= PAGE_SIZE {
                page.read_fragment(0, &mut remaining[..PAGE_SIZE]);
                copied += PAGE_SIZE;
            } else {
                copied += page.read_at(within, remaining);
            }
            within = 0;
        }
        Some(copied)
    }

    #[inline]
    pub fn write_direct_existing(&self, offset: usize, buf: &[u8]) -> Option<usize> {
        if buf.is_empty() {
            return Some(0);
        }
        let requested_end = offset.checked_add(buf.len())?;
        let first_idx = offset / PAGE_SIZE;
        let mut within = offset & (PAGE_SIZE - 1);
        let direct = self.direct.rlock();
        let written = if buf.len() <= PAGE_SIZE - within {
            let page = direct.get(first_idx)?.as_ref()?;
            page.write_fragment(within, buf);
            buf.len()
        } else {
            // Verify all target pages are present before writing any bytes.
            let last_idx = (requested_end - 1) / PAGE_SIZE;
            let pages = direct.get(first_idx..=last_idx)?;
            if pages.iter().any(Option::is_none) { return None; }
            let mut copied = 0;
            for page in pages {
                let n = cmp::min(PAGE_SIZE - within, buf.len() - copied);
                page.as_ref().unwrap().write_fragment(within, &buf[copied..copied + n]);
                copied += n;
                within = 0;
            }
            copied
        };
        if requested_end > self.end.load(Ordering::Acquire) {
            self.update_end(requested_end);
        }
        Some(written)
    }
    /// An in-page hit never allocates or goes to disk. Require the whole
    /// request to fit. A miss must not update EOF or touch either buffer.
    /// Safety: ram must be a valid direct-map address, accessible for len
    /// bytes in the requested direction under the owning VM guard.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) unsafe fn transfer_one(&self, offset: usize, ram: usize, len: usize, write: bool) -> Option<()> {
        unsafe { self.transfer_window(offset, ram, len, write, None) }
    }

    /// A write window borrows one disjoint cache page from the index or
    /// tree. The fd pins the cache. Initial access, full entry, VM changes,
    /// IRQ and fd changes all invalidate the borrow.
    ///
    /// Safety: as transfer_one. A nonempty window can only be reused in
    /// the same uninterrupted UP write/seek slice with the same user RAM.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) unsafe fn transfer_window(&self, offset: usize, ram: usize, len: usize,
        write: bool, mut window: Option<&mut [usize]>) -> Option<()>
    {
        let within = offset % PAGE_SIZE;
        let base = offset - within;
        let mut hit = None;
        if let Some(words) = window.as_deref_mut() {
            if words[0] != 0 && words[1] == base {
                // SAFETY: no eviction or VM mutation in this slice.
                hit = Some((unsafe { &*(words[0] as *const Page) }, words[2]));
            } else {
                // Never reuse stale EOF after a write to a different page.
                words[0] = 0;
            }
        }
        let end = hit.map_or_else(|| self.end(), |(_, end)| end);
        if offset > end || len > PAGE_SIZE - within || (!write && len > end - offset) {
            return None;
        }
        let direct;
        // A multi-page write can populate the authoritative tree without
        // building the optional dense index. Keep alias detection active
        // for those pages, too. Both locks follow direct -> pages.
        let tree;
        let page = if let Some((page, _)) = hit {
            page
        } else {
            direct = self.direct.rlock();
            if let Some(Some(page)) = direct.get(offset / PAGE_SIZE) {
                page.as_ref()
            } else {
                tree = self.pages.rlock();
                tree.get(&base)?.as_ref()
            }
        };
        // A shared mapping can point back into this exact frame. Falling
        // through to fast_copy would treat two overlapping virtual aliases
        // as disjoint. Use a single frame view and memmove semantics.
        if hit.is_none() && ram.wrapping_sub(hal::constant::Constant::KERNEL_ADDR_SPACE.start)
            / PAGE_SIZE == page.ppn().0 {
            let user = ram % PAGE_SIZE;
            if len > PAGE_SIZE - user { return None; }
            let (src, dst) = if write { (user, within) } else { (within, user) };
            if src != dst {
                page.frame.range_ppn.get_slice_mut::<u8>().copy_within(src..src + len, dst);
            }
            // A read into this writable shared mapping also changes the page.
            if write || src != dst { page.set_dirty(); }
            if write && offset + len > end { self.end.store(offset + len, Ordering::Release); }
            return Some(());
        }
        // Build the exact disjoint ranges once. The complete file and
        // user fragments were checked above and by resident_buffer.
        if write {
            let bytes = page.frame.range_ppn.get_slice_mut::<u8>();
            let dst = bytes.get_mut(within..within + len)?;
            // SAFETY: the VM and direct-index guards pin disjoint frames.
            let src = unsafe { core::slice::from_raw_parts(ram as *const u8, len) };
            copy_resident(dst, src);
            page.set_dirty();
            if offset + len > end { self.end.store(offset + len, Ordering::Release); }
            if let Some(words) = window {
                words[0] = core::ptr::from_ref(page) as usize;
                words[1] = base;
                words[2] = end.max(offset + len);
                // A write hit in __trap_resident requires the same file,
                // RAM, direction and length. With no intervening kernel
                // work this page remains dirty with unknown contents.
                words[3] = bytes.as_mut_ptr() as usize;
                words[4] = self.end.as_ptr() as usize;
            }
        } else {
            let src = page.get_slice::<u8>().get(within..within + len)?;
            // SAFETY: resident_buffer checked a writable user page.
            let dst = unsafe { core::slice::from_raw_parts_mut(ram as *mut u8, len) };
            copy_resident(dst, src);
        }
        Some(())
    }

    /// Read again from the same pinned description, without caching file
    /// contents. The only other admitted operation is a seek. Any write,
    /// IRQ, fault, close, task switch or other trap expires this window.
    ///
    /// Safety: same UP resident slice and writable, single-page direct
    /// mapping as transfer_one. Start with an empty window (word 0 = 0)
    /// and never reuse it for a different cache, direction or user RAM.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) unsafe fn repeat_read(&self, offset: usize, ram: usize, len: usize,
        window: &mut [usize]) -> Option<()>
    {
        let within = offset % PAGE_SIZE;
        let base = offset - within;
        if window[0] == 0 || window[1] != base {
            let end = self.end.load(Ordering::Acquire);
            let limit = end.checked_sub(base)?.min(PAGE_SIZE);
            let direct = self.direct.rlock();
            let Some(Some(page)) = direct.get(base / PAGE_SIZE) else {
                drop(direct);
                return unsafe { self.transfer_one(offset, ram, len, false) };
            };
            let addr = page.get_slice::<u8>().as_ptr() as usize;
            if ram & !(PAGE_SIZE - 1) == addr {
                // Aliasing reads can modify the source. Keep memmove and
                // dirty tracking in the common transfer implementation.
                drop(direct);
                return unsafe { self.transfer_one(offset, ram, len, false) };
            }
            window[0] = addr;
            window[1] = base;
            window[2] = limit;
        }
        if within + len > window[2] { return None; }
        // The fd pins the cache, and no cache mutation or reclaim can
        // run inside this uninterrupted single-core read/seek sequence.
        // User mappings may have changed bytes. Reload on every call.
        let src = unsafe { core::slice::from_raw_parts((window[0] + within) as *const u8, len) };
        let dst = unsafe { core::slice::from_raw_parts_mut(ram as *mut u8, len) };
        copy_resident(dst, src);
        Some(())
    }

    /// Gather from at most two adjacent cache pages into verified RAM
    /// fragments. Validate the entire source before the first user store.
    /// Safety: each non-empty fragment is a writable, single-page direct
    /// mapping under a live VM guard. Its range may overlap any other one.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) unsafe fn read_fragments(&self, offset: usize, dst: &[(usize, usize)]) -> Option<usize> {
        let len = dst.iter().map(|&(_, len)| len).sum::<usize>();
        if len == 0 || len > PAGE_SIZE || len > self.end().saturating_sub(offset)
            || offset > isize::MAX as usize - len { return None; }
        let first = offset / PAGE_SIZE;
        let last = (offset + len - 1) / PAGE_SIZE;
        let direct = self.direct.rlock();
        let tree;
        let fallback;
        let pages = match direct.get(first..=last) {
            Some(slice) if slice.iter().all(Option::is_some) => slice,
            _ => {
                tree = self.pages.rlock();
                let a = tree.get(&(first * PAGE_SIZE))?;
                let b = if first == last { a } else { tree.get(&(last * PAGE_SIZE))? };
                fallback = [Some(a.clone()), Some(b.clone())];
                &fallback[..]
            }
        };

        let mut pos = offset % PAGE_SIZE;
        for &(mut user, mut left) in dst {
            while left != 0 {
                let page = pages[pos / PAGE_SIZE].as_deref().unwrap();
                let within = pos % PAGE_SIZE;
                let n = left.min(PAGE_SIZE - within);
                // User buffers may alias each other, the iovec array,
                // or a writable mapping of the file being read.
                if user.wrapping_sub(hal::constant::Constant::KERNEL_ADDR_SPACE.start)
                    / PAGE_SIZE == page.ppn().0 {
                    page.frame.range_ppn.get_slice_mut::<u8>()
                        .copy_within(within..within + n, user % PAGE_SIZE);
                    page.set_dirty();
                } else {
                    let src = &page.get_slice::<u8>()[within..within + n];
                    // SAFETY: construct only one checked fragment at a
                    // time, in vector order, with a disjoint source page.
                    let out = unsafe { core::slice::from_raw_parts_mut(user as *mut u8, n) };
                    copy_resident(out, src);
                }
                pos += n;
                user += n;
                left -= n;
            }
        }
        Some(len)
    }

    // Extend a densely indexed cache by one fully initialized page.
    // Only non-reclaiming reserves are usable from the masked UP entry.
    // For sparse or tree-backed files a fault, hole, growth allocation
    // or alias must be resolved by the full write path.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn append_resident(&self, base: usize, src: &[u8],
        window: Option<&mut [usize]>) -> Option<()> {
        let idx = base / PAGE_SIZE;
        if idx >= DIRECT_MAX_PAGES || base % PAGE_SIZE != 0 || src.is_empty()
            || src.len() > PAGE_SIZE || !self.dense.load(Ordering::Relaxed)
            || self.end() != base || !crate::mm::allocator::heap_allocator::metadata_headroom()
        { return None; }
        let mut direct = self.direct.wlock();
        if direct.len() != idx || idx == direct.capacity() { return None; }
        // Preserve the allocator's clean-page proof only for the
        // unpublished frame. A whole-page write needs no such reserve.
        let (run, clean) = if src.len() == PAGE_SIZE {
            (crate::mm::allocator::try_short_run(1)?, false)
        } else {
            crate::mm::allocator::try_private_frame()?
        };
        let frame = crate::mm::allocator::try_page_owner(run)?;
        let bytes = frame.range_ppn.get_slice_mut::<u8>();
        let (head, tail) = bytes.split_at_mut(src.len());
        copy_resident(head, src);
        if !clean { crate::utils::fast_zero(tail); }
        let addr = bytes.as_mut_ptr() as usize;
        let page = Arc::try_new(Page {
            is_dirty: core::sync::atomic::AtomicBool::new(true), index: base, frame,
            contents: core::sync::atomic::AtomicU8::new(0),
        }).ok()?;
        let ptr = Arc::as_ptr(&page);
        direct.push(Some(page));
        self.end.store(base + src.len(), Ordering::Release);
        if let Some(words) = window {
            // Same layout as transfer_window. The newly allocated frame
            // cannot alias the pinned user page. It starts dirty.
            words[0] = ptr as usize;
            words[1] = base;
            words[2] = base + src.len();
            words[3] = addr;
            words[4] = self.end.as_ptr() as usize;
        }
        Some(())
    }

    // Sequential extension of a cache-only file. The common first write
    // to a new page used to search the direct index twice and then walk
    // the ordered map once for lookup and once again for insertion.
    // An unmapped sparse gap, existing EOF page or a missing direct
    // prefix is left to the normal write path with no visible changes.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn append_page(&self, base: usize, buf: &[u8]) -> Option<usize> {
        if base & (PAGE_SIZE - 1) != 0 || buf.is_empty() || buf.len() > PAGE_SIZE
            || base >= DIRECT_MAX_PAGES * PAGE_SIZE || self.end() != base {
            return None;
        }
        let idx = base / PAGE_SIZE;
        if self.direct.rlock().len() != idx { return None; }
        // Frame allocation may evict other clean pages. Only lock the
        // cache for publication after the entire new frame is initialized.
        let new = Page::try_from_write(base, 0, buf)?;
        let mut direct = self.direct.wlock();
        if direct.len() != idx || direct.try_reserve(1).is_err() {
            return None;
        }
        if self.end() != base { return None; }
        if self.dense.load(Ordering::Relaxed) {
            direct.push(Some(new));
            self.end.store(base + buf.len(), Ordering::Release);
            return Some(buf.len());
        }
        let mut tree = self.pages.wlock();
        // A fallocate or a mapping may own a page even beyond EOF.
        // Do not replace that frame or split aliases in the cache.
        let alloc::collections::btree_map::Entry::Vacant(entry) = tree.entry(base)
            else { return None; };
        let stored = entry.insert(new);
        direct.push(Some(stored.clone()));
        self.end.store(base + buf.len(), Ordering::Release);
        Some(buf.len())
    }

    pub fn register_disk_cache(self: &Arc<Self>) {
        let mut caches = DISK_CACHES.lock();
        // Compact on growth, not on every inode creation. Keep enough
        // slack to amortize scans even with a large live working set.
        if caches.len() == caches.capacity() {
            caches.retain(|entry| entry.strong_count() != 0);
            let extra = caches.len().max(64);
            caches.reserve(extra);
        }
        caches.push(Arc::downgrade(self));
    }

    fn evict_clean_unmapped(&self, limit: usize) -> usize {
        // Every array-only page was dirtied at publication. Reclaim
        // must neither allocate an index nor discard these frames.
        #[cfg(not(feature = "smp"))]
        if self.dense.load(Ordering::Relaxed) { return 0; }
        let mut removed = 0;
        let mut direct = self.direct.wlock();
        let mut pages = self.pages.wlock();
        pages.retain(|&offset, page| {
            let idx = offset / PAGE_SIZE;
            let in_direct = idx < direct.len()
                && direct[idx]
                    .as_ref()
                    .is_some_and(|d| Arc::ptr_eq(d, page));
            // The temporary frame reference adds one owner. A third owner is
            // a mapping that must remain coherent with the cached frame.
            let expected_refs = 1 + usize::from(in_direct);
            let evict = removed < limit
                && !page.is_dirty()
                && Arc::strong_count(page) == expected_refs
                && page.frame().get_owners() == 2;
            if evict {
                removed += 1;
                if in_direct {
                    direct[idx] = None;
                }
            }
            !evict
        });
        removed
    }

    // Asking for st_blocks must not permanently switch a sequential
    // file to BTreeMap insertion. Dense slots have no holes, even when
    // an ftruncate extension makes EOF larger than the allocated prefix.
    pub(crate) fn resident_count(&self) -> usize {
        #[cfg(not(feature = "smp"))]
        if self.dense.load(Ordering::Relaxed) { return self.direct.rlock().len(); }
        self.pages.rlock().len()
    }

    /// get the cache inner
    pub fn get_pages(&self) -> &SpinRwLock<BTreeMap<usize, Arc<Page>>> {
        self.require_tree();
        &self.pages
    }
    /// get the page at file offset
    pub fn get_page(&self, offset: usize) -> Option<Arc<Page>> {
        assert!(offset % PAGE_SIZE == 0);
        let idx = offset / PAGE_SIZE;
        if idx < DIRECT_MAX_PAGES {
            if let Some(Some(page)) = self.direct.rlock().get(idx) {
                return Some(page.clone());
            }
        }
        self.pages.rlock().get(&offset).cloned()
    }
    /// insert the page at file offset
    pub fn insert_page(&self, offset: usize, page: Arc<Page>) {
        self.require_tree();
        assert!(offset % PAGE_SIZE == 0);
        let idx = offset / PAGE_SIZE;
        if idx < DIRECT_MAX_PAGES {
            let mut direct = self.direct.wlock();
            if idx >= direct.len() {
                direct.resize(idx + 1, None);
            }
            direct[idx] = Some(page.clone());
            self.pages.wlock().insert(offset, page);
        } else {
            self.pages.wlock().insert(offset, page);
        }
    }
    pub fn update_end(&self, offset: usize) {
        let end = self.end.load(Ordering::Acquire);
        // log::info!("updated end ({:#x} {:#x}) => {:#x}", end, offset, cmp::max(end, offset));
        self.end.store(cmp::max(end, offset), Ordering::Release);
    }
    pub fn end(&self) -> usize {
        self.end.load(Ordering::Acquire)
    }
    /// flush all dirty pages without holding the page cache lock across disk I/O
    pub fn flush(&self, inode: Arc<dyn Inode>) {
        self.require_tree();
        let dirty_pages: Vec<(usize, Arc<Page>)> = {
            let pages = self.pages.rlock();
            pages.iter()
                .filter(|(_, page)| page.is_dirty())
                .map(|(&offset, page)| (offset, page.clone()))
                .collect()
        };
        for (offset, page) in dirty_pages {
            if let Err(e) = inode.write_at(offset, page.get_slice::<u8>()) {
                log::warn!("[PageCache]: failed at flush offset {:#x}: {}", offset, e);
            } else {
                page.set_clean();
            }
        }
    }

    /// truncate the cache
    /// reduce the cache size if given size is smaller
    pub fn truncate(&self, tsize: usize) -> usize {
        if self.end() > tsize {
            let keep = tsize.div_ceil(PAGE_SIZE);
            let mut direct = self.direct.wlock();
            #[cfg(not(feature = "smp"))]
            if self.dense.load(Ordering::Relaxed) {
                let removed = direct.len().saturating_sub(keep);
                direct.truncate(keep);
                let tail = tsize % PAGE_SIZE;
                if tail != 0 {
                    if let Some(Some(page)) = direct.get(keep - 1) { page.zero_tail(tail); }
                }
                self.end.store(tsize, Ordering::Release);
                return removed;
            }
            if direct.len() > keep {
                direct.truncate(keep);
            }
            let mut pages = self.pages.wlock();
            let before = pages.len();
            if tsize == 0 {
                pages.clear();
            } else {
                pages.retain(|&offset, _| offset < tsize);
                let tail = tsize % PAGE_SIZE;
                if tail != 0 {
                    if let Some(page) = pages.get(&(tsize - tail)) {
                        page.zero_tail(tail);
                    }
                }
            }
            let removed = before - pages.len();
            self.end.store(tsize, Ordering::Release);
            return removed;
        }
        0
    }
}