//! Inode page cache for file data and shared memory.

use core::sync::atomic::{AtomicUsize, Ordering};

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

/// Page offsets are aligned. A sequential fault grows the prefix by one
/// slot. A jump never allocates the intervening slots. Each page belongs
/// to exactly one index and traversal remains in increasing file order.
#[derive(Default)]
pub struct PageIndex {
    prefix: Vec<Option<Arc<Page>>>,
    resident: usize,
    sparse: BTreeMap<usize, Arc<Page>>,
}

impl PageIndex {
    pub fn len(&self) -> usize {
        self.resident + self.sparse.len()
    }

    #[inline]
    pub fn get(&self, offset: &usize) -> Option<&Arc<Page>> {
        if offset % PAGE_SIZE != 0 {
            return None;
        }
        match self.prefix.get(offset / PAGE_SIZE) {
            Some(slot) => slot.as_ref(),
            None => self.sparse.get(offset),
        }
    }

    pub fn contains_key(&self, offset: &usize) -> bool {
        self.get(offset).is_some()
    }

    pub fn get_or_insert_with(&mut self, offset: usize, create: impl FnOnce() -> Arc<Page>) -> &Arc<Page> {
        if self.get(&offset).is_none() {
            self.insert(offset, create());
        }
        self.get(&offset).unwrap()
    }

    pub fn insert(&mut self, offset: usize, page: Arc<Page>) {
        assert!(offset % PAGE_SIZE == 0 && offset == page.index);
        let index = offset / PAGE_SIZE;
        if let Some(slot) = self.prefix.get_mut(index) {
            self.resident += usize::from(slot.is_none());
            *slot = Some(page);
        } else if index == self.prefix.len() && self.sparse.is_empty()
            && self.prefix.try_reserve(1).is_ok()
        {
            self.prefix.push(Some(page));
            self.resident += 1;
        } else {
            self.sparse.insert(offset, page);
        }
    }

    pub fn range(&self, range: core::ops::Range<usize>) -> impl Iterator<Item = (&usize, &Arc<Page>)> {
        let first = range.start.div_ceil(PAGE_SIZE).min(self.prefix.len());
        let end = range.end.div_ceil(PAGE_SIZE).min(self.prefix.len());
        self.prefix[first..end].iter().flatten().map(|page| (&page.index, page))
            .chain(self.sparse.range(range))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&usize, &Arc<Page>)> {
        self.range(0..usize::MAX)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&usize, &Arc<Page>) -> bool) {
        for slot in &mut self.prefix {
            if slot.as_ref().is_some_and(|p| !keep(&p.index, p)) {
                *slot = None;
                self.resident -= 1;
            }
        }
        while self.prefix.last().is_some_and(Option::is_none) {
            self.prefix.pop();
        }
        if self.prefix.is_empty() {
            self.prefix = Vec::new();
        }
        self.sparse.retain(|offset, page| keep(offset, page));
    }
}

pub struct PageCache {
    pages: SpinRwLock<PageIndex>,
    /// High-water mark of valid bytes, including unflushed extensions.
    end: AtomicUsize,
}

impl PageCache {
    /// create a new Page Cache
    pub fn new() -> Self {
        Self {
            pages: SpinRwLock::new(PageIndex::default()),
            end: AtomicUsize::new(0usize),
        }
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
        self.pages.wlock().retain(|_, page| {
            // The temporary frame reference adds one owner. A third owner is
            // a mapping that must remain coherent with the cached frame.
            let evict = removed < limit && !page.is_dirty() && Arc::strong_count(page) == 1
                && page.frame().get_owners() == 2;
            removed += usize::from(evict);
            !evict
        });
        removed
    }

    /// get the cache inner
    pub fn get_pages(&self) -> &SpinRwLock<PageIndex> {
        &self.pages
    }
    /// get the page at file offset
    pub fn get_page(&self, offset: usize) -> Option<Arc<Page>> {
        assert!(offset % PAGE_SIZE == 0);
        self.pages.rlock().get(&offset).cloned()
    }
    /// insert the page at file offset
    pub fn insert_page(&self, offset: usize, page: Arc<Page>) {
        assert!(offset % PAGE_SIZE == 0);
        self.pages.wlock().insert(offset, page);
    }
    pub fn update_end(&self, offset: usize) {
        if offset > self.end() {
            self.end.fetch_max(offset, Ordering::Release);
        }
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
            let mut pages = self.pages.wlock();
            let before = pages.len();
            pages.retain(|offset, _| *offset < tsize);
            let removed = before - pages.len();
            // Bytes past the new EOF must not reappear when a later
            // partial write extends this same resident page.
            let tail = tsize % PAGE_SIZE;
            if tail != 0 {
                if let Some(page) = pages.get(&(tsize - tail)) {
                    static ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
                    page.write_at(tail, &ZEROES[..PAGE_SIZE - tail]);
                }
            }
            self.end.store(tsize, Ordering::Release);
            return removed;
        }
        0
    }
}
