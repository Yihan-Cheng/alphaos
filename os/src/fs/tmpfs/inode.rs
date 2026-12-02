//! inode in memory

use core::cmp;

use alloc::{collections::BTreeMap, string::{String, ToString}, sync::{Arc, Weak}, vec::Vec};

use crate::{config::{BLOCK_SIZE, PAGE_SIZE}, fs::{page::{cache::PageCache, page::Page}, vfs::{inode::InodeMode, Inode, InodeInner}, Kstat, StatxTimestamp, SuperBlock, Xstat, XstatMask}, sync::mutex::SpinNoIrqLock, syscall::SysError};

pub struct TmpInode {
    inner: InodeInner,
    cache: Arc<PageCache>,
    symlink_path: SpinNoIrqLock<String>,
    pub(crate) user_xattrs: SpinNoIrqLock<BTreeMap<Vec<u8>, Vec<u8>>>,
}

unsafe impl Send for TmpInode {}
unsafe impl Sync for TmpInode {}

impl TmpInode {
    /// create a new tmp inode
    pub fn new(super_block: Weak<dyn SuperBlock>, mode: InodeMode) -> Arc<Self> {
        let inner = InodeInner::new(Some(super_block), mode, 0);
        let cache = Arc::new(PageCache::new());
        let symlink_path = SpinNoIrqLock::new(String::new());
        Arc::new(Self { inner, cache, symlink_path, user_xattrs: SpinNoIrqLock::new(BTreeMap::new()) })
    }

    fn resident_page(&self, offset: usize) -> Result<Arc<Page>, SysError> {
        if let Some(page) = self.cache.get_page(offset) {
            return Ok(page);
        }
        let mut pages = self.cache.get_pages().wlock();
        if let Some(page) = pages.get(&offset) {
            return Ok(page.clone());
        }
        let sb = self.inner.super_block.as_ref().and_then(Weak::upgrade);
        let quota = sb.as_ref().and_then(|sb| sb.inner().page_quota.as_ref());
        if quota.is_some_and(|quota| !quota.reserve()) {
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
        if let Some(sb) = self.inner.super_block.as_ref().and_then(Weak::upgrade) {
            if let Some(quota) = &sb.inner().page_quota {
                quota.release(count);
            }
        }
    }
}

impl Drop for TmpInode {
    fn drop(&mut self) {
        self.release_pages(self.cache.get_pages().rlock().len());
    }
}

impl Inode for TmpInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn sync(&self) -> Result<(), SysError> {
        // The resident pages are the file's storage. There is no backing device.
        Ok(())
    }

    fn cache(&self) -> Option<Arc<PageCache>> {
        Some(self.cache.clone())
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
        let size = self.inner.size();
        let mut read = 0;
        while read < buf.len() && offset + read < size {
            let pos = offset + read;
            let within_page = pos % PAGE_SIZE;
            let len = cmp::min(cmp::min(PAGE_SIZE - within_page, size - pos), buf.len() - read);
            let chunk = &mut buf[read..read + len];
            if let Some(page) = self.cache.get_page(pos - within_page) {
                page.read_at(within_page, chunk);
            } else {
                chunk.fill(0);
            }
            read += len;
        }
        Ok(read)
    }

    fn cache_write_at(self: Arc<Self>, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        self.check_write_mount().map_err(|err| -(err as i32))?;
        offset.checked_add(buf.len()).ok_or(-(SysError::EFBIG as i32))?;
        let mut written = 0;
        while written < buf.len() {
            let pos = offset + written;
            let within_page = pos % PAGE_SIZE;
            let page = match self.resident_page(pos - within_page) {
                Ok(page) => page,
                Err(err) if written == 0 => return Err(-(err as i32)),
                Err(_) => break,
            };
            written += page.write_at(within_page, &buf[written..]);
            page.set_dirty();
            self.cache.update_end(offset + written);
            self.inner.size.fetch_max(offset + written, core::sync::atomic::Ordering::AcqRel);
        }
        Ok(written)
    }

    fn create(&self, _name: &str, mode: InodeMode) -> Result<Arc<dyn Inode>, SysError> {
        self.check_write_mount()?;
        let sb = self.inode_inner().super_block.clone().unwrap();
        Ok(TmpInode::new(sb, mode))
    }

    fn remove(&self, _name: &str, _mode: InodeMode) -> Result<usize, i32> {
        // do nothing
        // when call unlink, the dentry will drop inode, becoming a neg dentry
        Ok(0)
    }

    fn truncate(&self, size: usize) -> Result<usize, SysError> {
        self.check_write_mount()?;
        if size < self.inner.size() {
            self.release_pages(self.cache.truncate(size));
            let tail = size % PAGE_SIZE;
            if tail != 0 {
                if let Some(page) = self.cache.get_page(size - tail) {
                    static ZEROES: [u8; PAGE_SIZE] = [0; PAGE_SIZE];
                    page.write_at(tail, &ZEROES[..PAGE_SIZE - tail]);
                }
            }
        } else {
            self.cache.update_end(size);
        }
        self.inner.set_size(size);
        Ok(size)
    }

    fn getattr(&self) -> Kstat {
        let inner = self.inode_inner();
        let size = inner.size();
        Kstat {
            st_dev: 0,
            st_ino: inner.ino as u64,
            st_mode: inner.mode().bits() as _,
            st_nlink: inner.nlink() as u32,
            st_uid: inner.uid(),
            st_gid: inner.gid(),
            st_rdev: 0,
            _pad0: 0,
            st_size: size as _,
            _pad1: 0,
            st_blksize: BLOCK_SIZE as _,
            st_blocks: (size / BLOCK_SIZE) as _,
            st_atime_sec: inner.atime().tv_sec as _,
            st_atime_nsec: inner.atime().tv_nsec as _,
            st_mtime_sec: inner.mtime().tv_sec as _,
            st_mtime_nsec: inner.mtime().tv_nsec as _,
            st_ctime_sec: inner.ctime().tv_sec as _,
            st_ctime_nsec: inner.ctime().tv_nsec as _,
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
        let size = inner.size();
        Xstat {
            stx_mask: mask.bits,
            stx_blksize: BLOCK_SIZE as _,
            stx_attributes: 0,
            stx_nlink: inner.nlink() as u32,
            stx_uid: inner.uid(),
            stx_gid: inner.gid(),
            stx_mode: inner.mode().bits() as _,
            stx_ino: inner.ino as u64,
            stx_size: size as _,
            stx_blocks: (size / BLOCK_SIZE) as _,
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
        inode.symlink_path.lock().push_str(target_path);
        Ok(inode)
    }

    fn readlink(&self) -> Result<String, SysError> {
        assert_eq!(self.inode_type(), InodeMode::LINK);
        Ok(self.symlink_path.lock().to_string())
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
