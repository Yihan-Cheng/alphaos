// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! inode in memory

use core::cmp;
use hal::addr::RangePPNHal;

use alloc::{boxed::Box, collections::BTreeMap, string::{String, ToString}, sync::{Arc, Weak}, vec::Vec};

use crate::{config::{BLOCK_SIZE, PAGE_SIZE}, fs::{page::{cache::PageCache, page::Page}, vfs::{inode::InodeMode, Inode, InodeInner}, Kstat, StatxTimestamp, SuperBlock, Xstat, XstatMask}, sync::mutex::SpinLock, syscall::SysError};

pub const SEAL_SEAL: u32 = 1;
pub const SEAL_SHRINK: u32 = 2;
pub const SEAL_GROW: u32 = 4;
pub const SEAL_WRITE: u32 = 8;
const SEAL_FUTURE_WRITE: u32 = 16;

struct MemfdState {
    seals: u32,
    shared_writers: usize,
}

/// Held by the shared writable-capable VMA and by any VMA derived from it.
pub struct MemfdMapping(Arc<TmpInode>);

impl Drop for MemfdMapping {
    fn drop(&mut self) {
        self.0.memfd.as_ref().unwrap().lock().shared_writers -= 1;
    }
}

struct TmpExtras {
    symlink_path: SpinLock<String>,
    user_xattrs: SpinLock<BTreeMap<Vec<u8>, Vec<u8>>>,
}

pub struct TmpInode {
    inner: InodeInner,
    // Quota identity is fixed before the root inode is published. Share
    // only that counter, never pin the mount through its own children.
    quota: Option<Arc<crate::fs::vfs::superblock::PageQuota>>,
    // Up to four dense pages in one owned range. A mapping, sparse
    // extension or truncation promotes it to individually owned pages.
    first: SpinLock<Option<crate::mm::FrameTracker>>,
    cache: spin::Once<Arc<PageCache>>,
    memfd: Option<Box<SpinLock<MemfdState>>>,
    extras: spin::Once<Box<TmpExtras>>,
    // Monotone eligibility. Never re-enable it after promotion or
    // extension, including when the last mapping or xattr disappears.
    #[cfg(not(feature = "smp"))]
    private_leaf: core::sync::atomic::AtomicBool,
    // Number of logical zero bytes at EOF still uninitialized in first.
    // Protected by first, or by unique ownership during recycling.
    #[cfg(not(feature = "smp"))]
    zero_tail: core::sync::atomic::AtomicU16,
}

const _: () = assert!(size_of::<TmpInode>() + 2 * size_of::<usize>() <= 256);

unsafe impl Send for TmpInode {}
unsafe impl Sync for TmpInode {}

impl TmpInode {
    // Called with the first-run lock held. Materialize before any direct
    // read, overwrite or promotion. The reservation always covers full EOF.
    #[inline]
    fn materialize(&self, run: &crate::mm::FrameTracker) {
        #[cfg(not(feature = "smp"))]
        {
            use core::sync::atomic::Ordering;
            let tail = self.zero_tail.load(Ordering::Relaxed) as usize;
            if tail != 0 {
                let end = self.inner.size();
                crate::utils::fast_zero(&mut run.range_ppn.get_slice_mut::<u8>()[end-tail..end]);
                self.zero_tail.store(0, Ordering::Relaxed);
            }
        }
        #[cfg(feature = "smp")]
        let _ = run;
    }

    fn page_cache(&self) -> &Arc<PageCache> {
        if let Some(cache) = self.cache.get() {
            return cache;
        }
        // Serialize promotion with short reads and writes. Publish only
        // after both the page and the length are visible in the cache.
        let mut first = self.first.lock();
        self.cache.call_once(|| {
            #[cfg(not(feature = "smp"))]
            self.private_leaf.store(false, core::sync::atomic::Ordering::Relaxed);
            // Defer the ordered map while an unmetered file grows by
            // sequential appends. A sparse write, a hole or a request for
            // the ordered index materializes the same Page objects once.
            #[cfg(not(feature = "smp"))]
            let cache = if self.memfd.is_none() && self.quota.is_none() {
                Arc::new(PageCache::new_dense())
            } else { Arc::new(PageCache::new()) };
            #[cfg(feature = "smp")]
            let cache = Arc::new(PageCache::new());
            if let Some(mut run) = first.take() {
                self.materialize(&run);
                let size = self.inner.size();
                let data = run.range_ppn.get_slice_mut::<u8>();
                if size < data.len() {
                    crate::utils::fast_zero(&mut data[size..]);
                }
                // Shorten the range before moving each page. At every
                // allocation boundary there is exactly one owner per page.
                let mut offset = 0;
                while run.range_ppn.start + 1 < run.range_ppn.end {
                    let start = run.range_ppn.start;
                    run.range_ppn.start = start + 1;
                    let frame = crate::mm::FrameTracker::new_in(start..start+1, crate::mm::allocator::FrameAllocator);
                    let page = Page::from_frame(offset, frame);
                    page.set_dirty();
                    cache.push_initial(offset, page);
                    offset += PAGE_SIZE;
                }
                let page = Page::from_frame(offset, run);
                page.set_dirty();
                cache.push_initial(offset, page);
                cache.update_end(size);
            }
            cache
        })
    }

    fn allocated_pages(&self) -> usize {
        if let Some(cache) = self.cache.get() {
            return cache.resident_count();
        }
        let first = self.first.lock();
        self.cache.get().map_or_else(|| first.as_ref().map_or(0, |run|
            run.range_ppn.end.0 - run.range_ppn.start.0),
            |cache| cache.resident_count())
    }

    /// create a new tmp inode
    pub fn new(super_block: Weak<dyn SuperBlock>, mode: InodeMode) -> Arc<Self> {
        let quota = super_block.upgrade().and_then(|sb| sb.inner().page_quota.clone());
        Arc::new(Self::with_seals(super_block, mode, None, quota))
    }

    pub fn new_memfd(super_block: Weak<dyn SuperBlock>, sealing: bool) -> Arc<Self> {
        let quota = super_block.upgrade().and_then(|sb| sb.inner().page_quota.clone());
        Arc::new(Self::with_seals(super_block, InodeMode::FILE | InodeMode::from_bits_truncate(0o777),
            Some(if sealing { 0 } else { SEAL_SEAL }), quota))
    }

    fn with_seals(super_block: Weak<dyn SuperBlock>, mode: InodeMode, seals: Option<u32>,
        quota: Option<Arc<crate::fs::vfs::superblock::PageQuota>>,
    ) -> Self {
        Self {
            inner: InodeInner::new(Some(super_block), mode, 0),
            #[cfg(not(feature = "smp"))]
            private_leaf: core::sync::atomic::AtomicBool::new(quota.is_none() && seals.is_none()),
            #[cfg(not(feature = "smp"))]
            zero_tail: core::sync::atomic::AtomicU16::new(0),
            quota,
            cache: spin::Once::new(),
            first: SpinLock::new(None),
            memfd: seals.map(|seals| Box::new(SpinLock::new(MemfdState { seals, shared_writers: 0 }))),
            extras: spin::Once::new(),
        }
    }

    // The unique inode borrow excludes other readers and writers.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn detach_link(&mut self) -> bool {
        let links = self.inner.nlink.get_mut();
        *links = links.saturating_sub(1);
        *links == 0
    }

    // Transfer the run out of the private inode, keeping the allocator
    // off the directory update path. Outer None is a miss, inner None
    // is a successfully retired empty file.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn take_last_link(&mut self) -> Option<Option<crate::mm::FrameTracker>> {
        if *self.inner.nlink.get_mut() != 1 || !*self.private_leaf.get_mut() { return None; }
        debug_assert!(self.quota.is_none() && self.cache.get_mut().is_none()
            && self.memfd.is_none() && self.extras.get_mut().is_none());
        *self.inner.nlink.get_mut() = 0;
        Some(self.first.get_mut().take())
    }

    // The private UP unlink already owns the inode and has reserved its
    // destination. Release the backing extent in place, without moving a
    // nested Option<FrameTracker> through the directory commit. The same
    // detach as retire_leaf handles empty files and all short run sizes.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(in crate::fs) fn retire_last_link(&mut self) -> bool {
        if *self.inner.nlink.get_mut() != 1 || !self.retire_leaf() { return false; }
        *self.inner.nlink.get_mut() = 0;
        true
    }

    #[cfg(not(feature = "smp"))]
    pub(crate) fn unmetered_dir(&self) -> bool {
        self.quota.is_none() && self.inner.mode().get_type() == InodeMode::DIR
    }

    // Called only with unique ownership of both the entry and inode. Do
    // not pin a frame, quota, mapping, xattrs or the old mount in the pool.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn retire_leaf(&mut self) -> bool {
        if !*self.private_leaf.get_mut() { return false; }
        debug_assert!(self.quota.is_none() && self.cache.get_mut().is_none()
            && self.memfd.is_none() && self.extras.get_mut().is_none());
        if let Some(run) = self.first.get_mut().take() {
            crate::mm::allocator::release_private(run);
        }
        true
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn reset_leaf(&mut self, mount: &Arc<dyn SuperBlock>, mode: InodeMode,
        uid: u32, gid: u32, stamp: crate::timer::ffi::TimeSpec) {
        // All optional storage is empty by retire_leaf's contract. Replace
        // the complete identity, timestamps, owner, length and permissions.
        *self.zero_tail.get_mut() = 0;
        self.inner.reset_regular(mount, mode, uid, gid, stamp);
    }

    /// Check the live mount flags and transfer the same mount reference
    /// into the new open file. No second downgrade/upgrade on this path.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn create_open(&self, mode: InodeMode, uid: u32, gid: u32, key: crate::fs::vfs::dentry::EntryName,
        parent: &Arc<dyn crate::fs::vfs::Dentry>)
        -> Result<(Arc<super::dentry::TmpDentry>, Arc<dyn Inode>, Arc<dyn SuperBlock>), SysError>
    {
        let weak = self.inner.super_block.as_ref().ok_or(SysError::ENOENT)?;
        let mount = weak.upgrade().ok_or(SysError::ENOENT)?;
        if mount.inner().mount_flags().contains(crate::fs::vfs::fstype::MountFlags::MS_RDONLY) {
            return Err(SysError::EROFS);
        }
        let key = if self.quota.is_none() {
            match crate::fs::vfs::dentry::reuse_leaf(key, parent, &mount, mode, uid, gid) {
                Ok((child, inode)) => return Ok((child, inode, mount)),
                Err(key) => key,
            }
        } else { key };
        let (child, inode) = self.alloc_leaf(weak, mode, uid, gid, key, parent)?;
        Ok((child, inode, mount))
    }

    // Keep large constructors and their failure cleanups off the stack
    // when the directory has a previously retired leaf available.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn alloc_leaf(&self, weak: &Weak<dyn SuperBlock>, mode: InodeMode, uid: u32, gid: u32,
        key: crate::fs::vfs::dentry::EntryName, parent: &Arc<dyn crate::fs::vfs::Dentry>)
        -> Result<(Arc<super::dentry::TmpDentry>, Arc<dyn Inode>), SysError>
    {
        let inode = Arc::try_new(Self::with_seals(weak.clone(), mode, None, self.quota.clone()))
            .map_err(|_| SysError::ENOMEM)?;
        inode.inner.set_uid(uid);
        inode.inner.set_gid(gid);
        let child = super::dentry::TmpDentry::new_child(key, parent, inode.clone())?;
        Ok((child, inode))
    }

    fn extras(&self) -> &TmpExtras {
        #[cfg(not(feature = "smp"))]
        self.private_leaf.store(false, core::sync::atomic::Ordering::Relaxed);
        self.extras.call_once(|| Box::new(TmpExtras {
            symlink_path: SpinLock::new(String::new()),
            user_xattrs: SpinLock::new(BTreeMap::new()),
        }))
    }

    pub(crate) fn user_xattrs(&self) -> &SpinLock<BTreeMap<Vec<u8>, Vec<u8>>> {
        &self.extras().user_xattrs
    }

    pub fn seals(&self) -> Result<u32, SysError> {
        Ok(self.memfd.as_ref().ok_or(SysError::EINVAL)?.lock().seals)
    }

    pub fn add_seals(&self, new: u32) -> Result<(), SysError> {
        if new & !(SEAL_SEAL | SEAL_GROW | SEAL_SHRINK | SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
            return Err(SysError::EINVAL);
        }
        let mut state = self.memfd.as_ref().ok_or(SysError::EINVAL)?.lock();
        if state.seals & SEAL_SEAL != 0 {
            return Err(SysError::EPERM);
        }
        if new & SEAL_WRITE != 0 && state.shared_writers != 0 {
            return Err(SysError::EBUSY);
        }
        state.seals |= new;
        Ok(())
    }

    pub fn begin_shared_mapping(self: &Arc<Self>, write: bool) -> Result<Option<Arc<MemfdMapping>>, SysError> {
        let Some(memfd) = &self.memfd else { return Ok(None); };
        let mut state = memfd.lock();
        if state.seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
            return if write { Err(SysError::EPERM) } else { Ok(None) };
        }
        state.shared_writers += 1;
        Ok(Some(Arc::new(MemfdMapping(self.clone()))))
    }

    pub fn check_shared_write(&self, mapping: Option<&Arc<MemfdMapping>>) -> Result<(), SysError> {
        if self.memfd.is_some() && mapping.is_none() {
            return Err(SysError::EACCES);
        }
        Ok(())
    }

    pub fn seek_extent(&self, offset: usize, seek_data: bool) -> Result<usize, SysError> {
        if self.inode_type() != InodeMode::FILE {
            return Err(SysError::EINVAL);
        }
        let pages = self.page_cache().get_pages().rlock();
        let size = self.inner.size();
        if offset >= size {
            return Err(SysError::ENXIO);
        }

        let page_start = offset / PAGE_SIZE * PAGE_SIZE;
        if seek_data {
            return pages.range(page_start..size).next()
                .map(|(&page, _)| page.max(offset)).ok_or(SysError::ENXIO);
        }
        let mut next = page_start;
        for (&page, _) in pages.range(page_start..size) {
            if page != next {
                break;
            }
            next += PAGE_SIZE;
        }
        Ok(next.max(offset).min(size))
    }

    pub fn allocate_range(&self, mode: u32, offset: usize, len: usize) -> Result<(), SysError> {
        const KEEP_SIZE: u32 = 1;
        const PUNCH_HOLE: u32 = 2;
        const ZERO_RANGE: u32 = 0x10;
        if self.inode_type() != InodeMode::FILE {
            return Err(SysError::ENODEV);
        }
        self.check_write_mount()?;
        let end = offset.checked_add(len).ok_or(SysError::EFBIG)?;
        let state = self.memfd.as_ref().map(|memfd| memfd.lock());
        let seals = state.as_ref().map_or(0, |state| state.seals);
        let size = self.inner.size();
        if mode == KEEP_SIZE | PUNCH_HOLE {
            if seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
                return Err(SysError::EPERM);
            }
            self.punch_hole(offset, end.min(size));
        } else if mode & !(KEEP_SIZE | ZERO_RANGE) == 0 {
            let zero = mode & ZERO_RANGE != 0;
            if (end > size && seals & SEAL_GROW != 0)
                || (zero && seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0)
            {
                return Err(SysError::EPERM);
            }
            self.preallocate_pages(offset, end)?;
            if zero {
                static ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
                let pages = self.page_cache().get_pages().rlock();
                let start = offset / PAGE_SIZE * PAGE_SIZE;
                for (&page_start, page) in pages.range(start..end) {
                    let first = offset.saturating_sub(page_start);
                    let last = PAGE_SIZE.min(end - page_start);
                    page.write_at(first, &ZEROES[..last - first]);
                    page.set_dirty();
                }
            }
            if mode & KEEP_SIZE == 0 && end > size {
                self.page_cache().update_end(end);
                self.inner.set_size(end);
            }
        } else {
            return Err(SysError::EOPNOTSUPP);
        }
        self.inner.update_mtime();
        Ok(())
    }

    fn preallocate_pages(&self, offset: usize, end: usize) -> Result<(), SysError> {
        let start = offset / PAGE_SIZE * PAGE_SIZE;
        let mut pages = self.page_cache().get_pages().wlock();
        let missing = (end - start).div_ceil(PAGE_SIZE) - pages.range(start..end).count();
        let (_, free) = crate::mm::allocator::frame_counts();
        // Preallocation must leave enough frames for page tables and device buffers.
        if missing > free.saturating_sub(1024) {
            return Err(SysError::ENOSPC);
        }
        let quota = self.quota.as_deref();
        let mut staged = Vec::new();
        staged.try_reserve_exact(missing).map_err(|_| SysError::ENOMEM)?;
        if quota.is_some_and(|quota| !quota.reserve(missing)) {
            return Err(SysError::ENOSPC);
        }
        for pos in (start..end).step_by(PAGE_SIZE) {
            if pages.contains_key(&pos) {
                continue;
            }
            let Some(page) = Page::try_new(pos) else {
                if let Some(quota) = quota {
                    quota.release(missing);
                }
                return Err(SysError::ENOMEM);
            };
            staged.push((pos, page));
        }
        pages.extend(staged);
        Ok(())
    }

    fn punch_hole(&self, offset: usize, end: usize) {
        if offset >= end {
            return;
        }
        // Promoted private runs are in both page indices. Otherwise mmap
        // could resurrect a removed frame after a new write to that hole.
        self.page_cache().forget_direct(offset, end);
        let mut pages = self.page_cache().get_pages().wlock();
        let first_page = offset / PAGE_SIZE * PAGE_SIZE;
        let last_page = (end - 1) / PAGE_SIZE * PAGE_SIZE;
        static ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
        let old_count = pages.len();
        pages.retain(|page_offset, page| {
            if *page_offset < first_page || *page_offset > last_page {
                return true;
            }
            let start = offset.saturating_sub(*page_offset);
            let len = (end - *page_offset).min(PAGE_SIZE) - start;
            // Also zero the page for any existing shared mapping before removing it
            // from the cache. Retain mapped pages to preserve shared physical identity.
            page.write_at(start, &ZEROES[..len]);
            start != 0 || len != PAGE_SIZE || page.frame().get_owners() > 2
        });
        self.release_pages(old_count - pages.len());
    }

    fn resident_page(&self, offset: usize) -> Result<Arc<Page>, SysError> {
        if let Some(page) = self.page_cache().get_page(offset) {
            return Ok(page);
        }
        let mut pages = self.page_cache().get_pages().wlock();
        if let Some(page) = pages.get(&offset) {
            return Ok(page.clone());
        }
        let quota = self.quota.as_deref();
        if quota.is_some_and(|quota| !quota.reserve(1)) {
            return Err(SysError::ENOSPC);
        }
        let Some(page) = Page::try_new(offset) else {
            if let Some(quota) = quota {
                quota.release(1);
            }
            return Err(SysError::ENOMEM);
        };
        pages.insert(offset, page.clone());
        Ok(page)
    }

    fn release_pages(&self, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(quota) = &self.quota {
            quota.release(count);
        }
    }

    // This never creates a page cache or promotes a short extent. A
    // punched hole, EOF, and any nonresident page take the ordinary path.
    #[cfg(not(feature = "smp"))]
    pub(super) fn readable_cache(&self) -> Option<&PageCache> {
        if self.inode_type() != InodeMode::FILE { return None; }
        let cache = self.cache.get()?;
        (cache.end() == self.inner.size()).then_some(cache.as_ref())
    }

    // A buffered writev can fill the last page and extend into a fresh one.
    // Require an already indexed frame with no user mapping. Otherwise
    // the first write could change the source of the second fragment.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(super) fn append_pair_in_page(&self, pos: usize, left: &[u8], right: &[u8])
        -> Option<usize>
    {
        let within = pos % PAGE_SIZE;
        let n = left.len().checked_add(right.len())?;
        if self.memfd.is_some() || self.quota.is_some()
            || self.inner.size() != pos { return None; }
        let end = pos.checked_add(n)?;
        if n > PAGE_SIZE - within {
            // A first crossing can still be backed by a private extent.
            // Promote before trying the pair, or its first fragment alone
            // could cause write_slow to materialize the ordered map.
            if n > PAGE_SIZE || self.inode_type() != InodeMode::FILE { return None; }
            let written = self.page_cache().append_split(pos, left, right)?;
            self.inner.set_size(end);
            return Some(written);
        }
        let cache = self.readable_cache()?;
        let written = cache.with_indexed_run(pos, 1, |pages| {
            let Some(page) = pages[0].as_ref() else { return 0; };
            if page.frame.get_owners() != 1 { return 0; }
            let data = page.frame.range_ppn.get_slice_mut::<u8>();
            let (a, b) = data[within..within + n].split_at_mut(left.len());
            crate::utils::fast_copy(a, left);
            crate::utils::fast_copy(b, right);
            page.set_dirty();
            n
        })?;
        if written == 0 { return None; }
        cache.update_end(end);
        self.inner.set_size(end);
        Some(written)
    }

    pub fn read_cached(&self, offset: usize, buf: &mut [u8]) -> usize {
        let size = self.inner.size();
        if offset >= size || buf.is_empty() {
            return 0;
        }
        let max_read = cmp::min(buf.len(), size - offset);
        let end_pos = offset + max_read;
        let start_page = offset & !(PAGE_SIZE - 1);
        let cache = if let Some(cache) = self.cache.get() {
            cache
        } else {
            if end_pos <= 4 * PAGE_SIZE {
                let first = self.first.lock();
                if let Some(frame) = first.as_ref() {
                    self.materialize(frame);
                    let src = frame.range_ppn.get_slice::<u8>();
                    crate::utils::fast_copy(&mut buf[..max_read], &src[offset..end_pos]);
                    return max_read;
                }
            }
            self.page_cache()
        };
        #[cfg(not(feature = "smp"))]
        if let Some(n) = cache.read_resident(offset, &mut buf[..max_read], false) {
            return n;
        }
        let pages = cache.get_pages().rlock();
        if end_pos - start_page <= PAGE_SIZE {
            let dst = &mut buf[..max_read];
            if let Some(page) = pages.get(&start_page) {
                page.read_at(offset - start_page, dst);
            } else {
                crate::utils::fast_zero(dst);
            }
            return max_read;
        }
        let mut cur_pos = offset;
        for (&page_off, page) in pages.range(start_page..end_pos) {
            if page_off > cur_pos {
                let gap = cmp::min(page_off - cur_pos, end_pos - cur_pos);
                crate::utils::fast_zero(&mut buf[cur_pos - offset..cur_pos - offset + gap]);
                cur_pos += gap;
                if cur_pos >= end_pos {
                    break;
                }
            }
            let within = cur_pos - page_off;
            let len = cmp::min(PAGE_SIZE - within, end_pos - cur_pos);
            page.read_at(within, &mut buf[cur_pos - offset..cur_pos - offset + len]);
            cur_pos += len;
        }
        if cur_pos < end_pos {
            crate::utils::fast_zero(&mut buf[cur_pos - offset..max_read]);
        }
        max_read
    }

    pub fn write_cached(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        let sb = self.inner.super_block.as_ref().and_then(Weak::upgrade);
        self.write_on_mount(offset, buf, sb.as_deref())
    }

    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn try_write_resident(&self, buf: &[u8], copy: usize) -> bool {
        self.private_leaf.load(core::sync::atomic::Ordering::Relaxed)
            && self.inner.size() == 0 && self.try_first_write(buf, copy)
    }

    // On UP the monotonic private-leaf flag is cleared *before* cache
    // promotion. A true value certifies no quota, seals or page cache.
    // There is no suspension, reclaim or callback into the inode between
    // this check and installing the first run under its ordinary lock.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    fn try_first_write(&self, buf: &[u8], copy: usize) -> bool {
        let n = buf.len();
        debug_assert!(n.wrapping_sub(1) < 4 * PAGE_SIZE && self.inner.size() == 0);
        let mut first = self.first.lock();
        if first.is_some() { return false; }
        debug_assert!(self.quota.is_none() && self.memfd.is_none() && self.cache.get().is_none());
        let Some(run) = crate::mm::allocator::try_short_run(n.div_ceil(PAGE_SIZE)) else {
            return false;
        };
        // Real storage for every byte, even when a verified source tail
        // can be represented lazily. No change to blocks or allocation errors.
        debug_assert!(copy <= n);
        if copy != 0 {
            crate::utils::copy_resident(&mut run.range_ppn.get_slice_mut::<u8>()[..copy], &buf[..copy]);
        }
        const _: () = assert!(4 * PAGE_SIZE <= u16::MAX as usize);
        self.zero_tail.store((n - copy) as u16, core::sync::atomic::Ordering::Relaxed);
        *first = Some(run);
        self.inner.set_size(n);
        true
    }

    #[inline]
    pub(super) fn write_on_mount(
        &self, offset: usize, buf: &[u8], sb: Option<&dyn SuperBlock>,
    ) -> Result<usize, SysError> {
        if sb.is_some_and(|sb| sb.inner().mount_flags()
            .contains(crate::fs::vfs::fstype::MountFlags::MS_RDONLY))
        {
            return Err(SysError::EROFS);
        }
        #[cfg(not(feature = "smp"))]
        if offset == 0 && buf.len().wrapping_sub(1) < 4 * PAGE_SIZE
            && self.private_leaf.load(core::sync::atomic::Ordering::Relaxed)
            && self.inner.size() == 0
        {
            if self.try_first_write(buf, buf.len()) { return Ok(buf.len()); }
            return self.write_slow(offset, buf);
        }
        self.write_existing(offset, buf)
    }

    // Keep page-cache promotion, holes and pre-existing storage off the
    // initial-write stack. SMP always performs the full locked recheck.
    #[inline(never)]
    fn write_existing(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        // Lock once for both the first write and private overwrites. Only
        // a dense first write can allocate a new run. Fragmentation, seals
        // and quotas retain page-at-a-time allocation and short writes.
        let end = buf.len();
        if end != 0 && end <= 4 * PAGE_SIZE && offset <= 4 * PAGE_SIZE - end
            && self.quota.is_none() && self.memfd.is_none() && self.cache.get().is_none()
        {
            let mut first = self.first.lock();
            // Serialize promotion with page_cache(). New owners only see
            // copied bytes. Zero any gap before publishing a longer size.
            if self.cache.get().is_none() {
                if let Some(run) = first.as_ref() {
                    self.materialize(run);
                    let finish = offset + end;
                    let dst = run.range_ppn.get_slice_mut::<u8>();
                    if finish <= dst.len() {
                        let size = self.inner.size();
                        if offset > size { crate::utils::fast_zero(&mut dst[size..offset]); }
                        crate::utils::fast_copy(&mut dst[offset..finish], buf);
                        if finish > size { self.inner.set_size(finish); }
                        return Ok(end);
                    }
                } else if offset == 0 && self.inner.size() == 0 {
                    if let Some(run) = crate::mm::allocator::try_short_run(end.div_ceil(PAGE_SIZE)) {
                        crate::utils::fast_copy(&mut run.range_ppn.get_slice_mut::<u8>()[..end], buf);
                        *first = Some(run);
                        self.inner.set_size(end);
                        return Ok(end);
                    }
                }
            }
        }
        #[cfg(not(feature = "smp"))]
        if self.memfd.is_none() && end != 0 {
            if let Some(cache) = self.cache.get() {
                // Only unmetered private files may grow through the
                // common append path. Quotas, seals and preallocated
                // holes retain ordinary page admission and accounting.
                if self.quota.is_none() && offset & (PAGE_SIZE - 1) == 0
                    && offset == self.inner.size()
                {
                    if let Some(n) = cache.append_page(offset, buf) {
                        self.inner.set_size(offset + n);
                        return Ok(n);
                    }
                }
                // Other direct writes must find an already charged page.
                if let Some(n) = cache.write_direct_existing(offset, buf) {
                    if offset + n > self.inner.size() { self.inner.set_size(offset + n); }
                    return Ok(n);
                }
            }
        }
        self.write_slow(offset, buf)
    }

    #[inline(never)]
    fn write_slow(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        offset.checked_add(buf.len()).ok_or(SysError::EFBIG)?;
        let state = self.memfd.as_ref().map(|memfd| memfd.lock());
        let seals = state.as_ref().map_or(0, |state| state.seals);
        if seals & (SEAL_WRITE | SEAL_FUTURE_WRITE) != 0 {
            return Err(SysError::EPERM);
        }
        let buf = if seals & SEAL_GROW != 0 && !buf.is_empty() {
            let max = self.inner.size().saturating_sub(offset);
            if max == 0 {
                return Err(SysError::EPERM);
            }
            &buf[..buf.len().min(max)]
        } else {
            buf
        };
        if buf.is_empty() {
            return Ok(0);
        }
        let quota = self.quota.as_deref();
        let end = offset + buf.len();
        if end <= PAGE_SIZE && self.cache.get().is_none() {
            let mut first = self.first.lock();
            if self.cache.get().is_none() {
                if first.is_none() {
                    if quota.is_some_and(|q| !q.reserve(1)) {
                        return Err(SysError::ENOSPC);
                    }
                    let Some(frame) = crate::mm::allocator::frames_alloc(1) else {
                        if let Some(q) = quota {
                            q.release(1);
                        }
                        return Err(SysError::ENOMEM);
                    };
                    *first = Some(frame);
                }
                // Private first page: reads are bounded by size, and truncate,
                // fallocate and mmap all promote through page_cache(). Only
                // initialize newly visible bytes, including gaps before writes.
                let size = self.inner.size();
                let run = first.as_ref().unwrap();
                self.materialize(run);
                let dst = run.range_ppn.get_slice_mut::<u8>();
                if size < offset {
                    crate::utils::fast_zero(&mut dst[size..offset]);
                }
                crate::utils::fast_copy(&mut dst[offset..end], buf);
                if end > size {
                    self.inner.set_size(end);
                }
                return Ok(buf.len());
            }
        }
        let cache = self.page_cache();
        // Keep the dense index when a single fragment straddles EOF's
        // last page. This also handles a writev with one empty piece.
        #[cfg(not(feature = "smp"))]
        if self.memfd.is_none() && quota.is_none() && offset == self.inner.size()
            && buf.len() <= PAGE_SIZE
        {
            let appended = if offset % PAGE_SIZE == 0 {
                cache.append_page(offset, buf)
            } else {
                cache.append_split(offset, buf, &[])
            };
            if let Some(n) = appended {
                self.inner.set_size(offset + n);
                return Ok(n);
            }
        }
        let mut pages = cache.get_pages().wlock();
        #[cfg(not(feature = "smp"))]
        let mut last_insert = None;
        let mut written = 0;
        while written < buf.len() {
            let pos = offset + written;
            let within_page = pos & (PAGE_SIZE - 1);
            let page_offset = pos - within_page;
            let page = match pages.entry(page_offset) {
                alloc::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                alloc::collections::btree_map::Entry::Vacant(entry) => {
                    if quota.is_some_and(|q| !q.reserve(1)) {
                        if written == 0 {
                            return Err(SysError::ENOSPC);
                        }
                        break;
                    }
                    let Some(new_page) = Page::try_new_uninit(page_offset) else {
                        if let Some(q) = quota {
                            q.release(1);
                        }
                        if written == 0 {
                            return Err(SysError::ENOMEM);
                        }
                        break;
                    };
                    // Only zero unwritten prefix/suffix of this brand-new page.
                    let write_len = cmp::min(PAGE_SIZE - within_page, buf.len() - written);
                    let page_slice = new_page.frame.range_ppn.get_slice_mut::<u8>();
                    if within_page > 0 {
                        crate::utils::fast_zero(&mut page_slice[..within_page]);
                    }
                    if within_page + write_len < PAGE_SIZE {
                        crate::utils::fast_zero(&mut page_slice[within_page + write_len..]);
                    }
                    #[cfg(not(feature = "smp"))]
                    if buf.len() <= PAGE_SIZE && last_insert.is_none() {
                        last_insert = Some((page_offset, new_page.clone()));
                    }
                    entry.insert(new_page)
                }
            };
            written += page.write_at(within_page, &buf[written..]);
            page.set_dirty();
        }
        // A rewrite within EOF needs no atomic read-modify-write.
        if written > 0 && offset + written > self.inner.size() {
            cache.update_end(offset + written);
            self.inner.size.fetch_max(offset + written, core::sync::atomic::Ordering::AcqRel);
        }
        // Do not take the direct lock under the tree lock. On UP there
        // is no suspension from inserting the page through publishing it.
        drop(pages);
        #[cfg(not(feature = "smp"))]
        if let Some((pos, page)) = last_insert { cache.index_written(pos, page); }
        else if written > PAGE_SIZE { cache.index_run(offset, offset + written); }
        Ok(written)
    }
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        if let Some(quota) = &self.quota {
            quota.release(self.allocated_pages());
        }
    }
}

impl Inode for TmpInode {
    fn supports_borrowed_stream(&self) -> bool { true }

    fn as_tmp(&self) -> Option<&TmpInode> { Some(self) }

    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn sync(&self) -> Result<(), SysError> {
        // The resident pages are the file's storage. There is no backing device.
        Ok(())
    }

    fn cache(&self) -> Option<Arc<PageCache>> {
        Some(self.page_cache().clone())
    }

    fn read_page_at(self: Arc<Self>, offset: usize) -> Option<Arc<Page>> {
        let size = self.inner.size();
        if offset >= size {
            log::debug!("[Tmp Inode]: read_page_at: reach EOF, offset: {} size: {}", offset, size);
            return None;
        }
        self.resident_page(offset).ok()
    }

    fn cache_read_at(self: Arc<Self>, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        Ok(self.read_cached(offset, buf))
    }

    fn cache_write_at(self: Arc<Self>, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        self.write_cached(offset, buf).map_err(|err| -(err as i32))
    }

    fn create(&self, _name: &str, mode: InodeMode) -> Result<Arc<dyn Inode>, SysError> {
        self.check_write_mount()?;
        let sb = self.inode_inner().super_block.clone().unwrap();
        Ok(Arc::try_new(Self::with_seals(sb, mode, None, self.quota.clone())).map_err(|_| SysError::ENOMEM)?)
    }

    fn remove(&self, _name: &str, _mode: InodeMode) -> Result<usize, i32> {
        // do nothing
        // when call unlink, the dentry will drop inode, becoming a neg dentry
        Ok(0)
    }

    fn truncate(&self, size: usize) -> Result<usize, SysError> {
        self.check_write_mount()?;
        let state = self.memfd.as_ref().map(|memfd| memfd.lock());
        let seals = state.as_ref().map_or(0, |state| state.seals);
        let old_size = self.inner.size();
        if (size < old_size && seals & SEAL_SHRINK != 0) || (size > old_size && seals & SEAL_GROW != 0) {
            return Err(SysError::EPERM);
        }
        if size == old_size && size == 0 && self.cache.get().is_none() {
            return Ok(0);
        }
        if size < old_size {
            let mut pages = self.page_cache().get_pages().wlock();
            let before = pages.len();
            pages.retain(|offset, _| *offset < size);
            self.release_pages(before - pages.len());
            drop(pages);
            self.page_cache().truncate(size);
            let tail = size % PAGE_SIZE;
            if tail != 0 {
                if let Some(page) = self.page_cache().get_page(size - tail) {
                    static ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
                    page.write_at(tail, &ZEROES[..PAGE_SIZE - tail]);
                }
            }
        } else {
            self.page_cache().update_end(size);
        }
        self.inner.set_size(size);
        Ok(size)
    }

    fn getattr(&self) -> Kstat {
        let inner = self.inode_inner();
        let mode = inner.mode();
        let size = inner.size();
        let atime = inner.atime();
        let mtime = inner.mtime();
        let ctime = inner.ctime();
        Kstat {
            st_dev: 0,
            st_ino: inner.ino as u64,
            st_mode: mode.bits() as _,
            st_nlink: inner.nlink() as u32,
            st_uid: inner.uid(),
            st_gid: inner.gid(),
            st_rdev: 0,
            _pad0: 0,
            st_size: size as _,
            _pad1: 0,
            st_blksize: (if mode.get_type() == InodeMode::FILE { PAGE_SIZE } else { BLOCK_SIZE }) as _,
            st_blocks: (self.allocated_pages() * (PAGE_SIZE / 512)) as _,
            st_atime_sec: atime.tv_sec as _,
            st_atime_nsec: atime.tv_nsec as _,
            st_mtime_sec: mtime.tv_sec as _,
            st_mtime_nsec: mtime.tv_nsec as _,
            st_ctime_sec: ctime.tv_sec as _,
            st_ctime_nsec: ctime.tv_nsec as _,
        }
    }

    fn getxattr(&self, mask: crate::fs::XstatMask) -> crate::fs::Xstat {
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
        let mode = inner.mode();
        let size = inner.size();
        Xstat {
            stx_mask: mask.bits,
            stx_blksize: (if mode.get_type() == InodeMode::FILE { PAGE_SIZE } else { BLOCK_SIZE }) as _,
            stx_attributes: 0,
            stx_nlink: inner.nlink() as u32,
            stx_uid: inner.uid(),
            stx_gid: inner.gid(),
            stx_mode: mode.bits() as _,
            stx_ino: inner.ino as u64,
            stx_size: size as _,
            stx_blocks: (self.allocated_pages() * (PAGE_SIZE / 512)) as _,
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

    // call by link_path inode parent
    fn symlink(&self, target_path: &str, _link_path: &str) -> Result<Arc<dyn Inode>, SysError> {
        self.check_write_mount()?;
        let sb = self.inode_inner().super_block.clone().unwrap();
        let inode = TmpInode::new(sb, InodeMode::LINK);
        inode.extras().symlink_path.lock().push_str(target_path);
        Ok(inode)
    }

    fn readlink(&self) -> Result<String, SysError> {
        assert_eq!(self.inode_type(), InodeMode::LINK);
        Ok(self.extras().symlink_path.lock().to_string())
    }

    fn link(&self, _target: &str) -> Result<usize, SysError> {
        self.check_write_mount()?;
        // link at dentry layer
        let old_link_nums = self.inode_inner().nlink();
        self.inode_inner().set_nlink(old_link_nums + 1);
        Ok(0)
    }
}

pub trait InodeContent {
    fn serialize(&self) -> String;
}

/// special system file: read only
pub struct TmpSysInode {
    inner: InodeInner,
    content: Arc<dyn InodeContent>,
}

unsafe impl Send for TmpSysInode {}
unsafe impl Sync for TmpSysInode {}

impl TmpSysInode {
    pub fn new(mode: InodeMode, content: Arc<dyn InodeContent>) -> Arc<Self> {
        let inner = InodeInner::new(
            None, 
            mode, 
            content.serialize().len()
        );
        Arc::new(Self { inner, content })
    }
}

impl Inode for TmpSysInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        let content = self.content.serialize();
        let size = content.len();
        self.inner.set_size(size);
        if offset > size {
            return Ok(0)
        }
        let read_size = cmp::min(buf.len(), size - offset);
        buf[..read_size].copy_from_slice(&content.as_bytes()[offset..offset+read_size]);
        Ok(read_size)
    }

    fn write_at(&self, _offset: usize, _buf: &[u8]) -> Result<usize, i32> {
        Ok(0)
    }

    fn getattr(&self) -> Kstat {
        let size = self.content.serialize().len();
        self.inode_inner().set_size(size);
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

    fn getxattr(&self, mask: crate::fs::XstatMask) -> crate::fs::Xstat {
        let size = self.content.serialize().len();
        self.inode_inner().set_size(size);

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

    fn truncate(&self, _size: usize) -> Result<usize, SysError> {
        Err(SysError::EROFS)
    }

    fn link(&self, _target: &str) -> Result<usize, SysError> {
        Err(SysError::EPERM)
    }

    fn is_unlinkable(&self) -> Result<(), SysError> {
        Err(SysError::EPERM)
    }

    fn support_splice(&self) -> Result<(), SysError> {
        Err(SysError::EINVAL)
    }
}

// example inode
pub struct EmptyFile;

impl InodeContent for EmptyFile {
    fn serialize(&self) -> String {
        "".to_string()
    }
}
