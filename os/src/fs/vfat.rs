//! FAT volumes over bounded block devices and loop devices.

use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::AtomicUsize;

use async_trait::async_trait;
use fatfs::{
    FileSystem, FsOptions, IoBase, LossyOemCpConverter, NullTimeProvider, Read, Seek, SeekFrom,
    Write,
};

use crate::{
    devices::BlockDevice,
    fs::{Kstat, OpenFlags, StatxTimestamp, Xstat, XstatMask},
    sync::mutex::{SpinLock, SpinNoIrqLock},
    syscall::SysError,
};

use super::{
    ext4::Disk,
    vfs::{
        fstype::{FSType, FSTypeInner, MountFlags},
        inode::InodeMode,
        superblock::BlockUsage,
        Dentry, DentryInner, DentryState, File, FileInner, Inode, InodeInner, SuperBlock,
        SuperBlockInner,
    },
};

type FatVolume = FileSystem<VolumeCursor, NullTimeProvider, LossyOemCpConverter>;
type FatStorage = SpinLock<Option<FatVolume>>;

struct VolumeCursor {
    disk: Arc<SpinLock<Disk>>,
    read_only: bool,
}

impl IoBase for VolumeCursor {
    type Error = ();
}

impl Read for VolumeCursor {
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, ()> {
        let mut disk = self.disk.lock();
        let remaining = disk.size().saturating_sub(disk.position());
        let count = bytes.len().min(remaining as usize);
        if count == 0 {
            return Ok(0);
        }
        disk.read_one(&mut bytes[..count]).map_err(|_| ())
    }
}

impl Write for VolumeCursor {
    fn write(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        if self.read_only {
            return Err(());
        }
        let mut disk = self.disk.lock();
        let remaining = disk.size().saturating_sub(disk.position());
        let count = bytes.len().min(remaining as usize);
        if count == 0 {
            return Ok(0);
        }
        disk.write_one(&bytes[..count]).map_err(|_| ())
    }

    fn flush(&mut self) -> Result<(), ()> {
        if self.read_only {
            Ok(())
        } else {
            self.disk.lock().flush().map_err(|_| ())
        }
    }
}

impl Seek for VolumeCursor {
    fn seek(&mut self, position: SeekFrom) -> Result<u64, ()> {
        let mut disk = self.disk.lock();
        let size = disk.size();
        let next = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => disk.position().checked_add_signed(offset),
            SeekFrom::End(offset) => size.checked_add_signed(offset),
        }
        .filter(|&offset| offset <= size)
        .ok_or(())?;
        disk.set_position(next);
        Ok(next)
    }
}

fn fat_error(error: fatfs::Error<()>) -> SysError {
    use fatfs::Error::*;
    match error {
        NotFound => SysError::ENOENT,
        AlreadyExists => SysError::EEXIST,
        DirectoryIsNotEmpty => SysError::ENOTEMPTY,
        NotEnoughSpace | WriteZero => SysError::ENOSPC,
        InvalidFileNameLength => SysError::ENAMETOOLONG,
        InvalidInput | UnsupportedFileNameCharacter => SysError::EINVAL,
        _ => SysError::EIO,
    }
}

pub struct VfatType(FSTypeInner);

impl VfatType {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(FSTypeInner::new("vfat")))
    }

    pub fn attach(
        fs: Arc<dyn FSType>,
        disk: Disk,
        cover: &Arc<dyn Dentry>,
        flags: MountFlags,
    ) -> Result<Arc<dyn SuperBlock>, SysError> {
        let disk = Arc::new(SpinLock::new(disk));
        let cursor = VolumeCursor {
            disk: disk.clone(),
            read_only: flags.contains(MountFlags::MS_RDONLY),
        };
        let volume = FileSystem::new(cursor, FsOptions::new()).map_err(|error| {
            if matches!(error, fatfs::Error::CorruptedFileSystem) {
                SysError::EINVAL
            } else {
                fat_error(error)
            }
        })?;
        let storage = Arc::new(SpinLock::new(Some(volume)));
        let inner = SuperBlockInner::new(None, fs);
        inner.set_mount_flags(flags);
        let sb: Arc<dyn SuperBlock> = Arc::new(VfatSuperBlock {
            inner,
            storage: storage.clone(),
            disk,
        });
        let root = Arc::new(VfatDentry(DentryInner::new(&cover.name(), cover.parent())));
        root.set_inode(Arc::new(VfatInode::new(
            Arc::downgrade(&sb),
            Arc::downgrade(&storage),
            VfatPath::new("", None),
            true,
            0,
        )));
        sb.set_root_dentry(root);
        Ok(sb)
    }
}

impl FSType for VfatType {
    fn inner(&self) -> &FSTypeInner {
        &self.0
    }
    fn mount(
        &'static self,
        _: &str,
        _: Option<Arc<dyn Dentry>>,
        _: MountFlags,
        _: Option<Arc<dyn BlockDevice>>,
    ) -> Option<Arc<dyn Dentry>> {
        None
    }
    fn kill_sb(&self) -> isize {
        -(SysError::EOPNOTSUPP as isize)
    }
}

struct VfatSuperBlock {
    inner: SuperBlockInner,
    storage: Arc<FatStorage>,
    disk: Arc<SpinLock<Disk>>,
}

impl SuperBlock for VfatSuperBlock {
    fn inner(&self) -> &SuperBlockInner {
        &self.inner
    }

    fn get_root_inode(&'static self, _: &str) -> Arc<dyn Inode> {
        self.inner.root.get().unwrap().inode().unwrap()
    }

    fn block_usage(&self) -> Result<Option<BlockUsage>, SysError> {
        let storage = self.storage.lock();
        let volume = storage.as_ref().ok_or(SysError::EIO)?;
        let stats = volume.stats().map_err(fat_error)?;
        Ok(Some(BlockUsage {
            block_size: stats.cluster_size(),
            blocks: stats.total_clusters().into(),
            free: stats.free_clusters().into(),
        }))
    }

    fn finish_unmount(&self) -> Result<(), SysError> {
        let result = self
            .storage
            .lock()
            .take()
            .map_or(Ok(()), |volume| volume.unmount().map_err(fat_error));
        if self.inner.mount_flags().contains(MountFlags::MS_RDONLY) {
            return result;
        }
        result.and(self.disk.lock().flush())
    }
}

struct VfatDentry(DentryInner);

impl Dentry for VfatDentry {
    fn dentry_inner(&self) -> &DentryInner {
        &self.0
    }

    fn new(&self, name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        Arc::new(VfatDentry(DentryInner::new(name, parent)))
    }

    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        let (readable, writable) = flags.read_write();
        let inner = FileInner {
            dentry: self,
            offset: AtomicUsize::new(0),
            flags: crate::fs::vfs::file::FileFlags::new(flags),
        };
        Some(Arc::new(VfatFile {
            inner,
            readable,
            writable,
        }))
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        let directory = self.inode().ok_or(SysError::ENOENT)?;
        if !directory.inode_type().is_dir() {
            return Err(SysError::ENOTDIR);
        }
        let mut result = Vec::new();
        for name in directory.ls() {
            if let Some(child) = self.get_child(&name).filter(|child| !child.is_negative()) {
                result.push(child);
            } else if let Some(inode) = directory.lookup(&name) {
                let child = self.new(&name, Some(self.clone()));
                child.set_inode(inode);
                self.add_child(child.clone());
                result.push(child);
            }
        }
        Ok(result)
    }

    fn new_neg_dentry(self: Arc<Self>, name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        let child = self.new(name, Some(self.clone()));
        child.set_state(DentryState::NEGATIVE);
        Ok(child)
    }
}

struct VfatPath {
    location: SpinLock<(String, Option<Arc<VfatPath>>)>,
}

impl VfatPath {
    fn new(name: &str, parent: Option<Arc<Self>>) -> Arc<Self> {
        Arc::new(Self {
            location: SpinLock::new((name.to_string(), parent)),
        })
    }

    fn relative(&self) -> String {
        let mut components = Vec::new();
        let mut location = self.location.lock().clone();
        while !location.0.is_empty() {
            components.push(location.0);
            let Some(parent) = location.1 else { break };
            location = parent.location.lock().clone();
        }
        components.reverse();
        components.join("/")
    }
}

pub(crate) struct VfatInode {
    inner: InodeInner,
    storage: Weak<FatStorage>,
    path: Arc<VfatPath>,
}

impl VfatInode {
    fn new(
        sb: Weak<dyn SuperBlock>,
        storage: Weak<FatStorage>,
        path: Arc<VfatPath>,
        dir: bool,
        size: usize,
    ) -> Self {
        let mode = if dir {
            InodeMode::DIR | InodeMode::from_bits_truncate(0o777)
        } else {
            InodeMode::FILE | InodeMode::from_bits_truncate(0o666)
        };
        Self {
            inner: InodeInner::new(Some(sb), mode, size),
            storage,
            path,
        }
    }

    fn with_volume<T>(
        &self,
        action: impl FnOnce(&FatVolume) -> Result<T, fatfs::Error<()>>,
    ) -> Result<T, SysError> {
        let storage = self.storage.upgrade().ok_or(SysError::EIO)?;
        let storage = storage.lock();
        let filesystem = storage.as_ref().ok_or(SysError::EIO)?;
        action(filesystem).map_err(fat_error)
    }

    fn child_path(&self, name: &str) -> String {
        let parent = self.path.relative();
        if parent.is_empty() {
            name.to_string()
        } else {
            format!("{parent}/{name}")
        }
    }

    fn child(&self, name: &str, dir: bool, size: usize) -> Arc<dyn Inode> {
        let sb = self.inner.super_block.as_ref().unwrap().clone();
        Arc::new(Self::new(
            sb,
            self.storage.clone(),
            VfatPath::new(name, Some(self.path.clone())),
            dir,
            size,
        ))
    }

    pub(crate) fn move_to(&self, directory: &Self, name: &str) -> Result<(), SysError> {
        self.check_write_mount()?;
        // The FAT backend leaves the on-disk '..' entry alone during rename.
        let original_parent = self.path.location.lock().1.clone();
        if self.inode_type().is_dir()
            && !original_parent
                .as_ref()
                .is_some_and(|parent| Arc::ptr_eq(parent, &directory.path))
        {
            return Err(SysError::EOPNOTSUPP);
        }
        self.with_volume(|volume| {
            let source = self.path.relative();
            let target = directory.child_path(name);
            let root = volume.root_dir();
            root.rename(&source, &root, &target)?;
            *self.path.location.lock() = (name.to_string(), Some(directory.path.clone()));
            Ok(())
        })
    }

    fn set_file_offset(
        file: &mut fatfs::File<'_, VolumeCursor, NullTimeProvider, LossyOemCpConverter>,
        offset: usize,
        extend: bool,
    ) -> Result<bool, fatfs::Error<()>> {
        if offset > u32::MAX as usize {
            return Err(fatfs::Error::InvalidInput);
        }
        let requested = offset as u64;
        let mut position = file.seek(SeekFrom::Start(requested))?;
        if !extend {
            return Ok(position == requested);
        }
        let zeros = [0; 512];
        while position < requested {
            let count = (requested - position).min(zeros.len() as u64) as usize;
            file.write_all(&zeros[..count])?;
            position += count as u64;
        }
        Ok(true)
    }
}

impl Inode for VfatInode {
    fn inode_inner(&self) -> &InodeInner {
        &self.inner
    }

    fn lookup(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let path = self.child_path(name);
        self.with_volume(|volume| {
            let root = volume.root_dir();
            if root.open_dir(&path).is_ok() {
                return Ok(self.child(name, true, 0));
            }
            let size = root.open_file(&path)?.seek(SeekFrom::End(0))?;
            Ok(self.child(name, false, size as usize))
        })
        .ok()
    }

    fn ls(&self) -> Vec<String> {
        self.with_volume(|volume| {
            let mut directory = volume.root_dir();
            let path = self.path.relative();
            if !path.is_empty() {
                directory = directory.open_dir(&path)?;
            }
            let mut names = Vec::new();
            for entry in directory.iter() {
                let name = entry?.file_name();
                if name != "." && name != ".." {
                    names.push(name);
                }
            }
            Ok(names)
        })
        .unwrap_or_default()
    }

    fn create(&self, name: &str, mode: InodeMode) -> Result<Arc<dyn Inode>, SysError> {
        self.check_write_mount()?;
        if !matches!(mode.get_type(), InodeMode::DIR | InodeMode::FILE) {
            return Err(SysError::EOPNOTSUPP);
        }
        let name = name.trim_end_matches(['.', ' ']);
        if name.is_empty() {
            return Err(SysError::EINVAL);
        }
        let path = self.child_path(name);
        let directory = mode.is_dir();
        self.with_volume(|volume| {
            let root = volume.root_dir();
            if root.open_dir(&path).is_ok() || root.open_file(&path).is_ok() {
                return Err(fatfs::Error::AlreadyExists);
            }
            if directory {
                root.create_dir(&path)?;
            } else {
                root.create_file(&path)?.flush()?;
            }
            Ok(self.child(name, directory, 0))
        })
    }

    fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        if self.inode_type().is_dir() {
            return Err(SysError::EISDIR as i32);
        }
        self.with_volume(|volume| {
            let mut file = volume.root_dir().open_file(&self.path.relative())?;
            if !Self::set_file_offset(&mut file, offset, false)? {
                return Ok(0);
            }
            let mut count = 0;
            while count < buf.len() {
                let read = file.read(&mut buf[count..])?;
                if read == 0 {
                    break;
                }
                count += read;
            }
            Ok(count)
        })
        .map_err(|error| error as i32)
    }

    fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        self.check_write_mount().map_err(|error| error as i32)?;
        if self.inode_type().is_dir() {
            return Err(SysError::EISDIR as i32);
        }
        self.with_volume(|volume| {
            let mut file = volume.root_dir().open_file(&self.path.relative())?;
            Self::set_file_offset(&mut file, offset, true)?;
            let mut count = 0;
            while count < buf.len() {
                match file.write(&buf[count..]) {
                    Ok(0) => break,
                    Ok(bytes) => count += bytes,
                    Err(_) if count > 0 => break,
                    Err(error) => return Err(error),
                }
            }
            file.flush()?;
            self.inner.set_size((offset + count).max(self.inner.size()));
            Ok(count)
        })
        .map_err(|error| error as i32)
    }

    fn truncate(&self, size: usize) -> Result<usize, SysError> {
        self.check_write_mount()?;
        if self.inode_type().is_dir() {
            return Err(SysError::EISDIR);
        }
        self.with_volume(|volume| {
            let mut file = volume.root_dir().open_file(&self.path.relative())?;
            Self::set_file_offset(&mut file, size, true)?;
            file.truncate()?;
            file.flush()?;
            self.inner.set_size(size);
            Ok(0)
        })
    }

    fn unlink(&self) -> Result<usize, i32> {
        self.check_write_mount().map_err(|error| error as i32)?;
        self.with_volume(|volume| volume.root_dir().remove(&self.path.relative()).map(|()| 0))
            .map_err(|error| error as i32)
    }

    fn remove(&self, name: &str, _: InodeMode) -> Result<usize, i32> {
        self.lookup(name).ok_or(SysError::ENOENT as i32)?.unlink()
    }

    fn cache_read_at(self: Arc<Self>, offset: usize, buf: &mut [u8]) -> Result<usize, i32> {
        self.read_at(offset, buf)
    }

    fn cache_write_at(self: Arc<Self>, offset: usize, buf: &[u8]) -> Result<usize, i32> {
        self.write_at(offset, buf)
    }

    fn read_page_at(self: Arc<Self>, _: usize) -> Option<Arc<super::page::page::Page>> {
        None
    }

    fn symlink(&self, _: &str, _: &str) -> Result<Arc<dyn Inode>, SysError> {
        Err(SysError::EOPNOTSUPP)
    }
    fn link(&self, _: &str) -> Result<usize, SysError> {
        Err(SysError::EOPNOTSUPP)
    }
    fn readlink(&self) -> Result<String, SysError> {
        Err(SysError::EINVAL)
    }

    fn sync(&self) -> Result<(), SysError> {
        if self.inode_type().is_dir() {
            return Err(SysError::EOPNOTSUPP);
        }
        self.with_volume(|volume| volume.root_dir().open_file(&self.path.relative())?.flush())
    }

    fn getattr(&self) -> Kstat {
        let inode = &self.inner;
        let size = inode.size();
        Kstat {
            st_dev: 0,
            st_ino: inode.ino as u64,
            st_mode: inode.mode().bits(),
            st_nlink: 1,
            st_uid: inode.uid(),
            st_gid: inode.gid(),
            st_rdev: 0,
            _pad0: 0,
            st_size: size as i64,
            st_blksize: 512,
            _pad1: 0,
            st_blocks: size.div_ceil(512) as i64,
            st_atime_sec: inode.atime().tv_sec as isize,
            st_atime_nsec: inode.atime().tv_nsec as isize,
            st_mtime_sec: inode.mtime().tv_sec as isize,
            st_mtime_nsec: inode.mtime().tv_nsec as isize,
            st_ctime_sec: inode.ctime().tv_sec as isize,
            st_ctime_nsec: inode.ctime().tv_nsec as isize,
        }
    }

    fn getxattr(&self, mask: XstatMask) -> Xstat {
        let attr = self.getattr();
        let timestamp = || StatxTimestamp {
            tv_sec: 0,
            tv_nsec: 0,
        };
        Xstat {
            stx_mask: (mask
                & (XstatMask::STATX_SIZE
                    | XstatMask::STATX_BLOCKS
                    | XstatMask::STATX_TYPE
                    | XstatMask::STATX_MODE
                    | XstatMask::STATX_INO))
                .bits(),
            stx_blksize: 512,
            stx_attributes: 0,
            stx_nlink: 1,
            stx_uid: attr.st_uid,
            stx_gid: attr.st_gid,
            stx_mode: attr.st_mode as u16,
            stx_ino: attr.st_ino,
            stx_size: attr.st_size as u64,
            stx_blocks: attr.st_blocks as u64,
            stx_attributes_mask: 0,
            stx_atime: timestamp(),
            stx_btime: timestamp(),
            stx_ctime: timestamp(),
            stx_mtime: timestamp(),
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
}

struct VfatFile {
    inner: FileInner,
    readable: bool,
    writable: bool,
}

#[async_trait]
impl File for VfatFile {
    fn file_inner(&self) -> &FileInner {
        &self.inner
    }
    fn uses_default_poll(&self) -> bool {
        true
    }
    fn readable(&self) -> bool {
        self.readable
    }
    fn writable(&self) -> bool {
        self.writable
    }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        let position = self.pos();
        let count = self.read_at(position, buf).await?;
        self.set_pos(position + count);
        Ok(count)
    }

    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> {
        let position = if self.flags().contains(OpenFlags::O_APPEND) {
            self.size()
        } else {
            self.pos()
        };
        let count = self.write_at(position, buf).await?;
        self.set_pos(position + count);
        Ok(count)
    }

    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.inode()?
            .read_at(offset, buf)
            .map_err(SysError::from_i32)
    }

    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.inode()?
            .write_at(offset, buf)
            .map_err(SysError::from_i32)
    }
}
