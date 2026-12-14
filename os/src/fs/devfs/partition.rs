//! Expose validated primary DOS partitions through devfs.

use alloc::{boxed::Box, format, sync::Arc};
use core::{ops::Range, sync::atomic::AtomicUsize};

use async_trait::async_trait;

use crate::{
    devices::{buffer_cache::BufferCache, BlockDevice, DeviceMajor, DEVICE_MANAGER},
    fs::{
        ext4::Disk,
        vfs::{
            inode::InodeMode, Dentry, DentryInner, DentryState, File, FileInner, Inode, InodeInner,
        },
        Kstat, OpenFlags,
    },
    sync::mutex::SpinNoIrqLock,
    syscall::SysError,
};

const SECTOR_SIZE: usize = 512;

struct Partition {
    disk: Arc<dyn BlockDevice>,
    first_sector: usize,
    sector_count: usize,
}

impl BlockDevice for Partition {
    fn size(&self) -> u64 {
        self.sector_count as u64 * SECTOR_SIZE as u64
    }
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }
    fn buffer_cache(&self) -> Option<Arc<BufferCache>> {
        None
    }
    fn flush(&self) -> Result<(), SysError> {
        self.disk.flush()
    }

    fn direct_read_block(&self, block: usize, buf: &mut [u8]) {
        assert!(buf.len().div_ceil(SECTOR_SIZE) <= self.sector_count.saturating_sub(block));
        self.disk.direct_read_block(self.first_sector + block, buf);
    }

    fn direct_write_block(&self, block: usize, buf: &[u8]) {
        assert!(buf.len().div_ceil(SECTOR_SIZE) <= self.sector_count.saturating_sub(block));
        self.disk.direct_write_block(self.first_sector + block, buf);
    }
}

pub(super) fn add_partitions(root: Arc<dyn Dentry>) {
    let mut letter = b'a';
    let disks = DEVICE_MANAGER.lock().find_dev_by_major(DeviceMajor::Block);
    for device in disks {
        let Some(disk) = device.as_blk() else {
            continue;
        };
        if disk.block_size() != SECTOR_SIZE || disk.size() < SECTOR_SIZE as u64 {
            continue;
        }
        let mut table = [0; SECTOR_SIZE];
        disk.direct_read_block(0, &mut table);
        if table[510..] != [0x55, 0xaa] || letter > b'z' {
            continue;
        }
        let capacity = (disk.size() / SECTOR_SIZE as u64) as usize;
        let entries: [Option<Range<usize>>; 4] = core::array::from_fn(|index| {
            let start = 446 + index * 16;
            let entry = &table[start..start + 16];
            if !matches!(entry[0], 0 | 0x80) || matches!(entry[4], 0 | 5 | 15 | 0x85 | 0xee) {
                return None;
            }
            let first = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
            let count = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
            let end = first.checked_add(count)?;
            (first > 0 && count > 0 && end <= capacity).then_some(first..end)
        });
        let mut found = false;
        for (index, entry) in entries.iter().enumerate() {
            let Some(range) = entry else { continue };
            let overlaps = entries.iter().enumerate().any(|(other, entry)| {
                other != index
                    && entry.as_ref().is_some_and(|candidate| {
                        range.start < candidate.end && candidate.start < range.end
                    })
            });
            if overlaps {
                continue;
            }
            let first_sector = range.start;
            let sector_count = range.len();
            let partition = Arc::new(Partition {
                disk: disk.clone(),
                first_sector,
                sector_count,
            });
            let name = format!("vd{}{}", char::from(letter), index + 1);
            let dentry = Arc::new(PartitionDentry(DentryInner::new(&name, Some(root.clone()))));
            let super_block = root
                .inode()
                .and_then(|inode| inode.inode_inner().super_block.clone());
            let mode = InodeMode::BLOCK | InodeMode::from_bits_truncate(0o660);
            let inner = InodeInner::new(super_block, mode, partition.size() as usize);
            dentry.set_inode(Arc::new(PartitionInode {
                inner,
                device: partition,
                mount_in_use: Arc::new(core::sync::atomic::AtomicBool::new(false)),
            }));
            root.add_child(dentry);
            found = true;
        }
        if found {
            letter += 1;
        }
    }
}

pub struct PartitionInode {
    inner: InodeInner,
    device: Arc<Partition>,
    mount_in_use: Arc<core::sync::atomic::AtomicBool>,
}

impl PartitionInode {
    pub fn pin(&self, read_only: bool) -> Result<Arc<dyn BlockDevice>, SysError> {
        use core::sync::atomic::Ordering;
        if self.mount_in_use.swap(true, Ordering::AcqRel) {
            return Err(SysError::EBUSY);
        }
        Ok(Arc::new(MountedPartition {
            device: self.device.clone(),
            mount_in_use: self.mount_in_use.clone(),
            read_only,
        }))
    }
}

struct MountedPartition {
    device: Arc<Partition>,
    mount_in_use: Arc<core::sync::atomic::AtomicBool>,
    read_only: bool,
}

impl BlockDevice for MountedPartition {
    fn size(&self) -> u64 {
        self.device.size()
    }
    fn block_size(&self) -> usize {
        self.device.block_size()
    }
    fn buffer_cache(&self) -> Option<Arc<BufferCache>> {
        None
    }
    fn flush(&self) -> Result<(), SysError> {
        self.device.flush()
    }

    fn direct_read_block(&self, block: usize, buf: &mut [u8]) {
        self.device.direct_read_block(block, buf);
    }

    fn direct_write_block(&self, block: usize, buf: &[u8]) {
        assert!(!self.read_only);
        self.device.direct_write_block(block, buf);
    }
}

impl Drop for MountedPartition {
    fn drop(&mut self) {
        self.mount_in_use
            .store(false, core::sync::atomic::Ordering::Release);
    }
}

impl Inode for PartitionInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }
    fn sync(&self) -> Result<(), SysError> {
        self.device.flush()
    }

    fn getattr(&self) -> Kstat {
        let inode = &self.inner;
        Kstat {
            st_dev: 0,
            st_ino: inode.ino as u64,
            st_mode: inode.mode().bits(),
            st_nlink: 1,
            st_uid: inode.uid(),
            st_gid: inode.gid(),
            st_rdev: 0,
            _pad0: 0,
            st_size: self.device.size() as i64,
            st_blksize: SECTOR_SIZE as i32,
            _pad1: 0,
            st_blocks: (self.device.size() / SECTOR_SIZE as u64) as i64,
            st_atime_sec: inode.atime().tv_sec as isize,
            st_atime_nsec: inode.atime().tv_nsec as isize,
            st_mtime_sec: inode.mtime().tv_sec as isize,
            st_mtime_nsec: inode.mtime().tv_nsec as isize,
            st_ctime_sec: inode.ctime().tv_sec as isize,
            st_ctime_nsec: inode.ctime().tv_nsec as isize,
        }
    }
}

struct PartitionDentry(DentryInner);

impl Dentry for PartitionDentry {
    fn dentry_inner(&self) -> &DentryInner {
        &self.0
    }

    fn new(&self, name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        Arc::new(Self(DentryInner::new(name, parent)))
    }

    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        let inode = self.inode()?.downcast_arc::<PartitionInode>().ok()?;
        let inner = FileInner {
            dentry: self,
            offset: AtomicUsize::new(0),
            flags: crate::fs::vfs::file::FileFlags::new(flags),
        };
        let (readable, writable) = flags.read_write();
        Some(Arc::new(PartitionFile {
            inner,
            inode,
            readable,
            writable,
        }))
    }

    fn new_neg_dentry(self: Arc<Self>, name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let child = self.new(name, Some(self.clone()));
        child.set_state(DentryState::NEGATIVE);
        Ok(child)
    }
}

struct PartitionFile {
    inner: FileInner,
    inode: Arc<PartitionInode>,
    readable: bool,
    writable: bool,
}

#[async_trait]
impl File for PartitionFile {
    fn file_inner(&self) -> &FileInner {
        &self.inner
    }
    fn readable(&self) -> bool {
        self.readable
    }
    fn writable(&self) -> bool {
        self.writable
    }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        let offset = self.pos();
        let count = self.read_at(offset, buf).await?;
        self.set_pos(offset + count);
        Ok(count)
    }

    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        let offset = self.pos();
        let count = self.write_at(offset, buf).await?;
        self.set_pos(offset + count);
        Ok(count)
    }

    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        let mut disk = Disk::new(self.inode.device.clone());
        let limit = disk
            .size()
            .saturating_sub(offset as u64)
            .min(buf.len() as u64) as usize;
        disk.set_position(offset as u64);
        let mut count = 0;
        while count < limit {
            count += disk
                .read_one(&mut buf[count..limit])
                .map_err(SysError::from_i32)?;
        }
        Ok(count)
    }

    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        // A mounted filesystem exclusively owns writes to its partition.
        let pin = self.inode.pin(false)?;
        let mut disk = Disk::new(pin);
        let limit = disk
            .size()
            .saturating_sub(offset as u64)
            .min(buf.len() as u64) as usize;
        disk.set_position(offset as u64);
        let mut count = 0;
        while count < limit {
            count += disk
                .write_one(&buf[count..limit])
                .map_err(SysError::from_i32)?;
        }
        Ok(count)
    }
}
