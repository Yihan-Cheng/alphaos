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

pub struct PageCache {
    /// from file offset(should be page aligned)
    /// to the cached page
    /// TODO: now use BTreeMap to flush data from low off to high off
    /// to avoid the 'Seek Beyond file size' problem
    /// should fs support this?
    pages: SpinRwLock<BTreeMap<usize, Arc<Page>>>,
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
    pub fn get_pages(&self) -> &SpinRwLock<BTreeMap<usize, Arc<Page>>> {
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
            let mut remove_page_idxs = Vec::new();
            let mut pages = self.pages.wlock();
            for (&offset, _) in pages.iter() {
                if offset >= tsize {
                    remove_page_idxs.push(offset);
                }
            }
            let removed = remove_page_idxs.len();
            for page_idx in remove_page_idxs {
                pages.remove(&page_idx);
            }
            self.end.store(tsize, Ordering::Release);
            return removed;
        }
        0
    }
}