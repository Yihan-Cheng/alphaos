//! Page Cache
//! each inode will hold a page cache
//! (todos): 1. radix tree to manage the offset to page
//! 2. ahead read 

use core::{cmp, sync::atomic::{AtomicUsize, Ordering}};

use crate::{fs::vfs::Inode, sync::mutex::SpinRwLock};
use alloc::{collections::btree_map::BTreeMap, sync::{Arc, Weak}, vec::Vec};

use super::page::{Page, PAGE_SIZE};

// Only files with persistent backing may register for reclaim.
static DISK_CACHES: crate::sync::mutex::SpinNoIrqLock<Vec<Weak<PageCache>>> =
    crate::sync::mutex::SpinNoIrqLock::new(Vec::new());

pub fn reclaim_disk_cache_if_low() {
    const LOW_PAGES: usize = 8192;
    const TARGET_PAGES: usize = 16384;
    let (_, free) = crate::mm::allocator::frame_counts();
    if free >= LOW_PAGES {
        return;
    }
    let mut remaining = TARGET_PAGES - free;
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
}

impl PageCache {
    /// create a new Page Cache
    pub fn new() -> Self {
        Self {
            pages: SpinRwLock::new(BTreeMap::new()),
            direct: SpinRwLock::new(Vec::new()),
            end: AtomicUsize::new(0usize),
        }
    }

    #[inline]
    pub fn set_direct(&self, offset: usize, page: &Arc<Page>) {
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
        let mut slots = self.direct.wlock();
        let hi = end.div_ceil(PAGE_SIZE).min(slots.len());
        let lo = (start / PAGE_SIZE).min(hi);
        if hi == slots.len() {
            slots.truncate(lo);
        } else {
            slots[lo..hi].fill(None);
        }
    }

    // Only index a newly written page if doing so keeps the cache dense.
    // A sparse offset must not allocate a 16 MiB file's worth of pointers.
    // The tree is authoritative even if allocating the optional index fails.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn index_written(&self, offset: usize, page: Arc<Page>) {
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
        let last_idx = (offset + to_read - 1) / PAGE_SIZE;
        let direct = self.direct.rlock();
        if last_idx >= direct.len() {
            return None;
        }
        if first_idx == last_idx {
            let page = direct[first_idx].as_ref()?;
            if to_read == PAGE_SIZE {
                page.read_full((&mut buf[..PAGE_SIZE]).try_into().unwrap());
                return Some(PAGE_SIZE);
            }
            return Some(page.read_at(offset & (PAGE_SIZE - 1), &mut buf[..to_read]));
        }
        // Verify the whole request before mutating the destination.
        // A missing page used to leave a partial copy before fallback.
        let pages = &direct[first_idx..=last_idx];
        if pages.iter().any(Option::is_none) { return None; }
        let mut copied = 0;
        let mut within = offset & (PAGE_SIZE - 1);
        for page in pages {
            let page = page.as_ref().unwrap();
            let remaining = &mut buf[copied..to_read];
            if within == 0 && remaining.len() >= PAGE_SIZE {
                page.read_full((&mut remaining[..PAGE_SIZE]).try_into().unwrap());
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
        let last_idx = (requested_end - 1) / PAGE_SIZE;
        let direct = self.direct.rlock();
        if last_idx >= direct.len() {
            return None;
        }
        let written = if first_idx == last_idx {
            let page = direct[first_idx].as_ref()?;
            if buf.len() == PAGE_SIZE {
                page.write_full(buf.try_into().unwrap());
                PAGE_SIZE
            } else {
                let n = page.write_at(offset & (PAGE_SIZE - 1), buf);
                page.set_dirty();
                n
            }
        } else {
            // Verify all target pages are present before writing any bytes.
            for idx in first_idx..=last_idx {
                if direct[idx].is_none() {
                    return None;
                }
            }
            let mut copied = 0usize;
            let mut cur_off = offset;
            for idx in first_idx..=last_idx {
                let page = direct[idx].as_ref().unwrap();
                let n = page.write_at(cur_off & (PAGE_SIZE - 1), &buf[copied..]);
                page.set_dirty();
                copied += n;
                cur_off += n;
            }
            copied
        };
        if requested_end > self.end.load(Ordering::Acquire) {
            self.update_end(requested_end);
        }
        Some(written)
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

    /// get the cache inner
    pub fn get_pages(&self) -> &SpinRwLock<BTreeMap<usize, Arc<Page>>> {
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