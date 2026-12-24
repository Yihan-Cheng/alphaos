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

// After exhaustive reclaim, only the first SCAN_LEN entries may still
// have pages. Stable removal of expired entries only shortens this prefix.
// Refilling an empty disk cache invalidates the bound. Use an atomic since
// taking DISK_CACHES while holding the page lock would invert lock order.
static SCAN_LEN: AtomicUsize = AtomicUsize::new(usize::MAX);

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
#[cold]
pub fn reclaim_all_disk_cache() -> usize {
    let mut caches = DISK_CACHES.lock();
    // Refills during this pass must be visible to the next pass.
    let mut end = SCAN_LEN.swap(0, Ordering::AcqRel).min(caches.len());
    let mut reclaimed = 0;
    let mut i = 0;
    while i < end {
        let Some(cache) = caches[i].upgrade() else {
            end -= 1;
            caches.swap(i, end);
            caches.swap_remove(end);
            continue;
        };
        reclaimed += cache.evict_clean_unmapped(usize::MAX);
        // A dirty or mapped page can become eligible without insertion.
        // Always revisit its cache, even if this pass freed nothing.
        if cache.pages.rlock().len() == 0 {
            end -= 1;
            caches.swap(i, end);
        } else {
            i += 1;
        }
    }
    SCAN_LEN.fetch_max(end, Ordering::Release);
    reclaimed
}

/// Page zero lives beside the tree so one-page files never allocate a
/// tree node. Both parts share the same lock, including for mmap users.
#[derive(Default)]
pub struct PageMap {
    first: Option<Arc<Page>>,
    rest: BTreeMap<usize, Arc<Page>>,
}

impl PageMap {
    pub fn len(&self) -> usize {
        self.rest.len() + usize::from(self.first.is_some())
    }

    pub fn get(&self, offset: &usize) -> Option<&Arc<Page>> {
        if *offset == 0 { self.first.as_ref() } else { self.rest.get(offset) }
    }

    // For reclaimable maps use PageCache::insert_page or get_or_insert
    // so a new disk page is visible to reclaim. tmpfs and shm need no hint.
    pub fn insert(&mut self, offset: usize, page: Arc<Page>) {
        if offset == 0 {
            self.first = Some(page);
        } else {
            self.rest.insert(offset, page);
        }
    }

    pub fn get_or_try_insert<E>(&mut self, offset: usize, create: impl FnOnce() -> Result<Arc<Page>, E>)
        -> Result<&Arc<Page>, E>
    {
        use alloc::collections::btree_map::Entry;
        if offset == 0 {
            if self.first.is_none() {
                self.first = Some(create()?);
            }
            return Ok(self.first.as_ref().unwrap());
        }
        Ok(match self.rest.entry(offset) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(create()?),
        })
    }

    pub fn get_or_insert(&mut self, offset: usize, create: impl FnOnce() -> Arc<Page>) -> &Arc<Page> {
        self.get_or_try_insert(offset, || {
            let page = create();
            SCAN_LEN.store(usize::MAX, Ordering::Release);
            Ok::<_, core::convert::Infallible>(page)
        }).unwrap()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&usize, &Arc<Page>)> {
        self.first.iter().map(|page| (&0, page)).chain(self.rest.iter())
    }

    pub fn range(&self, bounds: impl core::ops::RangeBounds<usize>)
        -> impl Iterator<Item = (&usize, &Arc<Page>)>
    {
        let first = self.first.as_ref().filter(|_| bounds.contains(&0));
        first.into_iter().map(|page| (&0, page)).chain(self.rest.range(bounds))
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&usize, &mut Arc<Page>) -> bool) {
        if self.first.as_mut().is_some_and(|page| !keep(&0, page)) {
            self.first = None;
        }
        if !self.rest.is_empty() {
            self.rest.retain(keep);
        }
    }
}

pub struct PageCache {
    /// from file offset(should be page aligned)
    /// to the cached page
    /// TODO: now use BTreeMap to flush data from low off to high off
    /// to avoid the 'Seek Beyond file size' problem
    /// should fs support this?
    pages: SpinRwLock<PageMap>,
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
            pages: SpinRwLock::new(PageMap::default()),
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
        SCAN_LEN.store(caches.len(), Ordering::Release);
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
    pub fn get_pages(&self) -> &SpinRwLock<PageMap> {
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
        let mut pages = self.pages.wlock();
        pages.insert(offset, page);
        SCAN_LEN.store(usize::MAX, Ordering::Release);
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
            let mut pages = self.pages.wlock();
            let before = pages.len();
            pages.retain(|offset, _| *offset < tsize);
            let removed = before - pages.len();
            self.end.store(tsize, Ordering::Release);
            return removed;
        }
        0
    }
}