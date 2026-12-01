//! Page Cache
//! each inode will hold a page cache
//! (todos): 1. radix tree to manage the offset to page
//! 2. ahead read 

use core::{cmp, sync::atomic::{AtomicUsize, Ordering}};

use crate::{fs::vfs::Inode, sync::mutex::SpinRwLock};
use alloc::{collections::btree_map::BTreeMap, sync::Arc, vec::Vec};

use super::page::{Page, PAGE_SIZE};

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
    pub fn truncate(&self, tsize: usize) {
        if self.end() > tsize {
            let mut remove_page_idxs = Vec::new();
            let mut pages = self.pages.wlock();
            for (&offset, _) in pages.iter() {
                if offset >= tsize {
                    remove_page_idxs.push(offset);
                }
            }
            for page_idx in remove_page_idxs {
                pages.remove(&page_idx);
            }
            // A later extension must not expose bytes discarded by truncate.
            let tail = tsize % super::page::PAGE_SIZE;
            if tail != 0 {
                if let Some(page) = pages.get(&(tsize - tail)) {
                    page.zero_tail(tail);
                }
            }
            self.end.store(tsize, Ordering::Release);
        }
    }
}