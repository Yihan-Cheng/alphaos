// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! file system module: offer the file system interface
//! define the file trait
//! impl File for OSInode in `inode.rs`
//! impl Stdin and Stdout in `stdio.rs`
#![allow(missing_docs)]
pub mod stdio;
pub mod ext4;
pub mod vfat;
pub mod vfs;
pub mod pipefs;
pub mod page;
pub mod devfs;
pub mod utils;
pub mod fs;
// pub mod simplefs;
pub mod procfs;
pub mod tmpfs;
pub mod fanotify;
pub mod file_handle;

use devfs::{fstype::DevFsType, init_devfs};
use ext4::Ext4FSType;
use fatfs::FatType;
use log::*;
use procfs::{fstype::ProcFSType, init_procfs};
pub use stdio::{Stdin, Stdout};

use alloc::{boxed::Box, collections::btree_map::BTreeMap, string::{String, ToString}, sync::Arc};
use tmpfs::{fstype::TmpFSType, init_tmpfs};
use vfs::{fstype::{FSType, MountFlags}, DCACHE};

use crate::{devices::{DeviceMajor, DEVICE_MANAGER}, drivers::BLOCK_DEVICE, sync::mutex::{SpinNoIrq, SpinNoIrqLock}, syscall::SysError};
pub use ext4::Ext4SuperBlock;
pub use vfs::{SuperBlock, SuperBlockInner};

/// file system manager
/// hold the lifetime of all file system
/// maintain the mapping
pub static FS_MANAGER: SpinNoIrqLock<BTreeMap<String, Arc<dyn FSType>>> =
    SpinNoIrqLock::new(BTreeMap::new());

/// the default filesystem on disk
#[cfg(not(feature = "fat32"))]
pub const DISK_FS_NAME: &str = "ext4";

pub const SDCARD_NAME: &str = "sdcard";

#[cfg(not(feature = "fat32"))]
type DiskFSType = Ext4FSType;

#[cfg(feature = "fat32")]
pub const DISK_FS_NAME: &str = "fat32";


/// register all filesystem
/// we need this to borrow static reference to mount the fs
fn register_all_fs() {
    let diskfs = DiskFSType::new(DISK_FS_NAME);
    FS_MANAGER.lock().insert(diskfs.name().to_string(), diskfs);

    let sdcardfs = DiskFSType::new(SDCARD_NAME);
    FS_MANAGER.lock().insert(sdcardfs.name().to_string(), sdcardfs);

    for name in ["ext2", "ext3"] {
        FS_MANAGER.lock().insert(name.to_string(), Ext4FSType::new(name));
    }

    let vfat = vfat::VfatType::new();
    FS_MANAGER.lock().insert(vfat.name().to_string(), vfat);

    let devfs = DevFsType::new();
    FS_MANAGER.lock().insert(devfs.name().to_string(), devfs);

    let procfs = ProcFSType::new();
    FS_MANAGER.lock().insert(procfs.name().to_string(), procfs);

    let tmpfs = TmpFSType::new();
    FS_MANAGER.lock().insert(tmpfs.name().to_string(), tmpfs);
}

pub fn clone_filesystem(name: &str) -> Option<Arc<dyn FSType>> {
    FS_MANAGER.lock().get(name).cloned()
}

/// get the file system by name
pub fn get_filesystem(name: &str) -> &'static Arc<dyn FSType> {
    let arc = FS_MANAGER.lock().get(name).unwrap().clone();
    Box::leak(Box::new(arc))
}


fn is_whole_disk_ext4(device: &alloc::sync::Arc<dyn crate::devices::BlockDevice>) -> bool {
    if device.block_size() != 512 || device.size() < 2048 {
        return false;
    }
    let mut sector = [0; 512];
    device.direct_read_block(2, &mut sector);
    sector[56..58] == [0x53, 0xef]
}

/// init the file system
pub fn init() {
    register_all_fs();
    let mut disks = DEVICE_MANAGER.lock().find_dev_by_major(DeviceMajor::Block);
    // Preserve the historical two-drive assignment. With one drive, mount it as root.
    #[cfg(target_arch = "riscv64")]
    let root_name = "sda0";
    #[cfg(target_arch = "loongarch64")]
    let root_name = "sda1";
    let root_idx = if disks.len() == 1 {
        0
    } else {
        let historical = disks.iter().position(|d| d.meta().name == root_name);
        historical.filter(|&index| disks[index].clone().as_blk().is_some_and(|dev| is_whole_disk_ext4(&dev)))
            .or_else(|| disks.iter().position(|device| device.clone().as_blk()
                .is_some_and(|dev| is_whole_disk_ext4(&dev))))
            .or(historical)
            .expect("root disk missing")
    };
    let disk_device = disks.remove(root_idx).as_blk().expect("root device must be a disk");
    #[cfg(not(feature = "vf2"))]
    let sdcard_device = disks.into_iter().filter_map(|device| device.as_blk())
        .find(is_whole_disk_ext4);

    // create the ext4 file system using the block device
    let diskfs = get_filesystem(DISK_FS_NAME);
    let diskfs_root = diskfs.mount("/", None, MountFlags::empty(), Some(disk_device)).unwrap();

    #[cfg(not(feature = "vf2"))]
    if let Some(sdcard_device) = sdcard_device {
        let sdcard = get_filesystem(SDCARD_NAME);
        let sdcard_root = sdcard.mount("sdcard", Some(diskfs_root.clone()), MountFlags::empty(), Some(sdcard_device)).unwrap();
        diskfs_root.add_child(sdcard_root.clone());
        log::info!("[FS] insert path: {}", sdcard_root.path());
        DCACHE.lock().insert(sdcard_root.path(), sdcard_root);
    }
    

    // mount the dev file system under diskfs
    let devfs = get_filesystem("devfs");
    let devfs_root = devfs.mount("dev", Some(diskfs_root.clone()), MountFlags::empty(), None).unwrap();
    init_devfs(devfs_root.clone());
    diskfs_root.add_child(devfs_root.clone());
    log::info!("[FS] insert path: {}", devfs_root.path());
    DCACHE.lock().insert(devfs_root.path(), devfs_root);

    // mount the proc file system under diskfs
    let procfs = get_filesystem("procfs");
    let procfs_root = procfs.mount("proc", Some(diskfs_root.clone()), MountFlags::empty(), None).unwrap();
    init_procfs(procfs_root.clone());
    diskfs_root.add_child(procfs_root.clone());
    log::info!("[FS] insert path: {}", procfs_root.path());
    DCACHE.lock().insert(procfs_root.path(), procfs_root);

    // mount the tmp file system under diskfs
    let tmpfs = get_filesystem("tmpfs");
    let tmpfs_root = tmpfs.mount("tmp", Some(diskfs_root.clone()), MountFlags::empty(), None).unwrap();
    init_tmpfs(tmpfs_root.clone());
    diskfs_root.add_child(tmpfs_root.clone());
    log::info!("[FS] insert path: {}", tmpfs_root.path());
    DCACHE.lock().insert(tmpfs_root.path(), tmpfs_root);

    // Mount tmpfs on /var/tmp (standard Linux volatile tmpfs layout).
    // Ensure both /var and /var/tmp are attached to parent children maps AND DCACHE
    // so ext4 lookup never shadows the mountpoint.
    let var_dir = diskfs_root
        .get_child("var")
        .or_else(|| diskfs_root.clone().lookup_uncached_child("var"))
        .or_else(|| tmpfs.mount("var", Some(diskfs_root.clone()), MountFlags::empty(), None));
    if let Some(var_dir) = var_dir {
        diskfs_root.add_child(var_dir.clone());
        DCACHE.lock().insert(var_dir.path(), var_dir.clone());
        if let Some(var_tmp_root) = tmpfs.mount("tmp", Some(var_dir.clone()), MountFlags::empty(), None) {
            init_tmpfs(var_tmp_root.clone());
            var_dir.add_child(var_tmp_root.clone());
            log::info!("[FS] insert path: {}", var_tmp_root.path());
            DCACHE.lock().insert(var_tmp_root.path(), var_tmp_root);
        }
    }

    info!("[FS] fs finish init");
}

bitflags::bitflags! {
    /// Define in <uapi/linux/fcntl.h>
    pub struct AtFlags: i32 {
        /// Special value for dirfd used to indicate
        ///  openat should use the current working directory.
        const AT_FDCWD		        = -100;
        // Generic flags for the *at(2) family of syscalls.
        /// do not follow symbolic links.
        const AT_SYMLINK_NOFOLLOW   = 0x100;
        /// Follow symbolic links.
        const AT_SYMLINK_FOLLOW     = 0x400;
        /// Suppress terminal automount.
        const AT_NO_AUTOMOUNT		= 0x800;
        /// Allow empty relative pathname to operate on dirfd directly.
        const AT_EMPTY_PATH			= 0x1000;

        // These flags are currently statx(2)-specific, 
        // but they could be made generic in the future 
        // and so they should not be used for other per-syscall flags.

        /// Type of synchronisation required from statx()
        const AT_STATX_SYNC_TYPE	= 0x6000;
        /// Do whatever stat() does
        const AT_STATX_SYNC_AS_STAT	= 0x0000;
        /// Force the attributes to be sync'd with the server
        const AT_STATX_FORCE_SYNC   = 0x2000;
        /// Don't sync attributes with the server
        const AT_STATX_DONT_SYNC	= 0x4000;
        /// Apply to the entire subtree
        const AT_RECURSIVE			= 0x8000;

        // Per-syscall flags for the *at(2) family of syscalls.
        // Chronix: these flags should define inside the related syscall functions.
    }
}

bitflags::bitflags! {
    /// Define in <uapi/linux/fs.h>
    pub struct RwfFlags: i32 {
        /* high priority request, poll if possible */
        const RWF_HIPRI	            = 0x00000001;
        /* per-IO O_DSYNC */
        const RWF_DSYNC	            = 0x00000002;
        /* per-IO O_SYNC */
        const RWF_SYNC	            = 0x00000004;
        /* per-IO, return -EAGAIN if operation would block */
        const RWF_NOWAIT	        = 0x00000008;
        /* per-IO O_APPEND */
        const RWF_APPEND	        = 0x00000010;
        /* per-IO negation of O_APPEND */
        const RWF_NOAPPEND	        = 0x00000020;
        /* Atomic Write */
        const RWF_ATOMIC	        = 0x00000040;
        /* buffered IO that drops the cache after reading or writing data */
        const RWF_DONTCACHE	        = 0x00000080;
    }
}

bitflags::bitflags! {
    /// Define in <linux/include/linux/splice.h>
    pub struct SpliceFlags: u32 {
        /* move pages instead of copying */
        const SPLICE_F_MOVE	        = 0x01;	
        /* don't block on the pipe splicing */
        const SPLICE_F_NONBLOCK     = 0x02; 
        /* expect more data */
        const SPLICE_F_MORE	        = 0x04;
        /* pages passed in are a gift */	
        const SPLICE_F_GIFT	        = 0x08;

    }
}


bitflags::bitflags! {
    // Defined in <bits/fcntl-linux.h>.
    // File access mode (O_RDONLY, O_WRONLY, O_RDWR).
    // The file creation flags are O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL,
    // O_NOCTTY, O_NOFOLLOW, O_TMPFILE, and O_TRUNC.
    pub struct OpenFlags: i32 {
        // reserve 3 bits for the access mode
        // NOTE: bitflags do not encourage zero bit flag, we should not directly check `O_RDONLY`
        // const O_RDONLY      = 0;
        const O_WRONLY      = 1;
        const O_RDWR        = 2;
        const O_ACCMODE     = 3;
        /// If pathname does not exist, create it as a regular file.
        const O_CREAT       = 0o100;
        const O_EXCL        = 0o200;
        const O_NOCTTY      = 0o400;
        const O_TRUNC       = 0o1000;
        const O_APPEND      = 0o2000;
        const O_NONBLOCK    = 0o4000;
        const O_DSYNC       = 0o10000;
        const O_SYNC        = 0o4010000;
        const O_RSYNC       = 0o4010000;
        const O_DIRECTORY   = 0o200000;
        const O_NOFOLLOW    = 0o400000;
        const O_CLOEXEC     = 0o2000000;

        const O_ASYNC       = 0o20000;
        const O_DIRECT      = 0o40000;
        const O_LARGEFILE   = 0o100000;
        const O_NOATIME     = 0o1000000;
        const O_PATH        = 0o10000000;
        const O_TMPFILE     = 0o20200000;
    }
}

impl OpenFlags {
    /// Do not check validity for simplicity
    /// Return (readable, writable)
    pub fn read_write(&self) -> (bool, bool) {
        (self.readable(), self.writable())
    }
}

impl OpenFlags {
    pub const CREATION_FLAGS: Self = Self::O_CLOEXEC
        .union(Self::O_CREAT)
        .union(Self::O_DIRECTORY)
        .union(Self::O_EXCL)
        .union(Self::O_NOCTTY)
        .union(Self::O_NOFOLLOW)
        .union(Self::O_TMPFILE)
        .union(Self::O_TRUNC);

    pub fn readable(&self) -> bool {
        !self.contains(Self::O_WRONLY) || self.contains(Self::O_RDWR)
    }

    pub fn writable(&self) -> bool {
        self.contains(Self::O_WRONLY) || self.contains(Self::O_RDWR)
    }

    pub fn access_mode(&self) -> Self {
        self.intersection(Self::O_ACCMODE)
    }

    pub fn status(&self) -> Self {
        let mut ret = self.difference(Self::O_ACCMODE);
        ret.remove(Self::CREATION_FLAGS);
        ret
    }

    /// only update the flags in mask, while other remains unchange
    pub fn masked_set_flags(&self, new_flags: OpenFlags, mask: OpenFlags) -> Self {
        (*self & !mask) | (new_flags & mask)
    }
}

bitflags! {
    pub struct RenameFlags: i32 {
        /// Don't overwrite target
        const RENAME_NOREPLACE = 1 << 0;
        /// Exchange source and dest
        const RENAME_EXCHANGE = 1 << 1;
        /// Whiteout source
        const RENAME_WHITEOUT = 1 << 2;
    }
}

// Defined in <bits/struct_stat.h>
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct Kstat {
    /// device
    pub st_dev: u64,
    /// inode number
    pub st_ino: u64,
    /// file type
    pub st_mode: u32,
    /// number of hard links
    pub st_nlink: u32,
    /// user id
    pub st_uid: u32,
    /// user group id
    pub st_gid: u32,
    /// device no
    pub st_rdev: u64,
    _pad0: u64,
    /// file size
    pub st_size: i64,
    /// block size
    pub st_blksize: i32,
    _pad1: i32,
    /// number of blocks
    pub st_blocks: i64,
    /// last access time (s)
    pub st_atime_sec: isize,
    /// last access time (ns)
    pub st_atime_nsec: isize,
    /// last modify time (s)
    pub st_mtime_sec: isize,
    /// last modify time (ns)
    pub st_mtime_nsec: isize,
    /// last change time (s)
    pub st_ctime_sec: isize,
    /// last change time (ns)
    pub st_ctime_nsec: isize,
}


#[derive(Debug, Clone)]
#[repr(C)]
pub struct Xstat {
    /// Mask of bits indicating
    /// filled fields
    pub stx_mask: u32,
    /// Block size for filesystem I/O
    pub stx_blksize: u32,
    /// Extra file attribute indicators
    pub stx_attributes: u64,
    /// Number of hard links
    pub stx_nlink: u32,
    /// User ID of owner
    pub stx_uid: u32,
    /// Group ID of owner
    pub stx_gid: u32,
    /// File type and mode
    pub stx_mode: u16,
    /// Inode number
    pub stx_ino: u64,
    /// Total size in byte
    pub stx_size: u64,
    /// Number of 512B blocks allocated
    pub stx_blocks: u64,
    /// Mask to show what's supported
    /// in stx_attributes
    pub stx_attributes_mask: u64,

    // The following fields are file timestamps
    /// Last access
    pub stx_atime: StatxTimestamp,
    /// Creation 
    pub stx_btime: StatxTimestamp,
    /// Last status change
    pub stx_ctime: StatxTimestamp,
    /// Last modification
    pub stx_mtime: StatxTimestamp,

    // If this file represents a device, then the next two
    // fields contain the ID of the device
    /// Major ID
    pub stx_rdev_major: u32,
    /// Minor ID
    pub stx_rdev_minor: u32,

    // The next two fields contain the ID of the device
    // containing the filesystem where the file resides
    /// Major ID
    pub stx_dev_major: u32,
    /// Minor ID
    pub stx_dev_minor: u32,

    /// Mount ID
    pub stx_mnt_id: u64,

    // Direct I/O alignment restrictions
    pub stx_dio_mem_align: u32,
    pub std_dio_offset_align: u32,

    /// Subvolume identifier
    pub stx_subvol: u64,

    // Direct I/O atomic write limits
    pub stx_atomic_write_unit_min: u32,
    pub stx_atomic_write_unit_max: u32,
    pub stx_atomic_write_segments_max: u32,

    /// File offset alignment for direct I/O reads
    pub stx_dio_read_offset_align: u32,
}

#[derive(Debug, Clone)]
#[repr(C)]
pub struct StatxTimestamp {
    /// Seconds since the Epoch (UNIX time)
    pub tv_sec: i64, 
    /// Nanoseconds since tv_sec
    pub tv_nsec: u32,
}

bitflags! {
    /// Statx Mask
    pub struct XstatMask: u32 {
        /// Want stx_mode & S_IFMT
        const STATX_TYPE = 1 << 0;
        /// Want stx_mode & !S_IFMT
        const STATX_MODE = 1 << 1;
        /// Want stx_nlink
        const STATX_NLINK = 1 << 2;
        /// Want stx_uid
        const STATX_UID = 1 << 3;
        /// Want stx_gid
        const STATX_GID = 1 << 4;
        /// Want stx_atime
        const STATX_ATIME = 1 << 5;
        /// Want stx_mtime
        const STATX_MTIME = 1 << 6;
        /// Want stx_ctime
        const STATX_CTIME = 1 << 7;
        /// Want stx_ino
        const STATX_INO = 1 << 8;
        /// Want stx_size
        const STATX_SIZE = 1 << 9;
        /// Want stx_blocks
        const STATX_BLOCKS = 1 << 10;
        /// [All of the above]
        const STATX_BASIC_STATS = 1 << 11;
        /// Want stx_btime
        const STATX_BTIME = 1 << 12;
        /// The same as STATX_BASIC_STATS | STATX_BTIME.
        /// It is deprecated and should not be used.
        #[deprecated]
        const STATX_ALL = Self::STATX_BASIC_STATS.bits | Self::STATX_BTIME.bits;
        /// Want stx_mnt_id (since Linux 5.8)
        const STATX_MNT_ID = 1 << 13;
        /// Want stx_dio_mem_align and stx_dio_offset_align.
        /// (since Linux 6.1; support varies by filesystem)
        const STATX_DIOALIGN = 1 << 14;
        ///  Want stx_subvol
        /// (since Linux 6.10; support varies by filesystem)
        const STATX_SUBVOL = 1 << 15;
        /// Want stx_atomic_write_unit_min,
        /// stx_atomic_write_unit_max,
        /// and stx_atomic_write_segments_max.
        /// (since Linux 6.11; support varies by filesystem)
        const STATX_WRITE_ATOMIC = 1 << 16;
        /// Want stx_dio_read_offset_align.
        /// (since Linux 6.14; support varies by filesystem)
        const STATX_DIO_READ_ALIGN = 1 << 17;
    }
}

#[derive(Default, Debug, Clone, Copy)]
#[repr(C)]
#[allow(missing_docs)]
pub struct StatFs {
    pub f_type: i64,
    pub f_bsize: i64,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [i32; 2],
    pub f_namelen: isize,
    pub f_frsize: isize,
    pub f_flags: isize,
    pub f_spare: [isize; 4],
}

pub const BLKSSZGET: usize = 0x1268;


bitflags! {
    pub struct FanotifyFlags: u32 {
        // Notification classes
        const FAN_CLASS_PRE_CONTENT = 0x00000008;
        const FAN_CLASS_CONTENT = 0x00000004;
        const FAN_CLASS_NOTIF = 0x00000000; // Default
        
        // Additional flags
        const FAN_CLOEXEC = 0x00000001;
        const FAN_NONBLOCK = 0x00000002;
        const FAN_UNLIMITED_QUEUE = 0x00000010;
        const FAN_UNLIMITED_MARKS = 0x00000020;
        const FAN_REPORT_TID = 0x00000100;
        const FAN_ENABLE_AUDIT = 0x00000040;
        const FAN_REPORT_FID = 0x00000200;
        const FAN_REPORT_DIR_FID = 0x00000400;
        const FAN_REPORT_NAME = 0x00000800;
        const FAN_REPORT_TARGET_FID = 0x00001000;
        const FAN_REPORT_PIDFD = 0x00002000;
    }
}

impl FanotifyFlags {
    /// Get the notification class part of the flags
    /// should report error if specific multi class
    pub fn fan_class(&self) -> Result<FanotifyFlags, SysError> {
        if self.contains(Self::FAN_CLASS_CONTENT) && self.contains(Self::FAN_CLASS_PRE_CONTENT) {
            return Err(SysError::EINVAL)
        }
        Ok(*self & (Self::FAN_CLASS_PRE_CONTENT | Self::FAN_CLASS_CONTENT))
    }

    /// Validate flag combinations
    pub fn validate(&self) -> Result<(), SysError> {
        // Check notification class
        let class = self.fan_class()?;
        if class != Self::FAN_CLASS_PRE_CONTENT && 
           class != Self::FAN_CLASS_CONTENT && 
           class != Self::FAN_CLASS_NOTIF {
            return Err(SysError::EINVAL)
        }

        // Check FAN_REPORT_FID conflicts
        if self.contains(Self::FAN_REPORT_FID) {
            if self.contains(Self::FAN_CLASS_CONTENT) || 
               self.contains(Self::FAN_CLASS_PRE_CONTENT) {
                return Err(SysError::EINVAL);
            }
        }

        // Check FAN_REPORT_NAME requires FAN_REPORT_DIR_FID
        if self.contains(Self::FAN_REPORT_NAME) && !self.contains(Self::FAN_REPORT_DIR_FID) {
            return Err(SysError::EINVAL);
        }

        // Check FAN_REPORT_TARGET_FID requirements
        if self.contains(Self::FAN_REPORT_TARGET_FID) {
            if !self.contains(Self::FAN_REPORT_FID) || 
               !self.contains(Self::FAN_REPORT_DIR_FID) || 
               !self.contains(Self::FAN_REPORT_NAME) {
                return Err(SysError::EINVAL);
            }
        }

        // Check FAN_REPORT_PIDFD conflicts
        if self.contains(Self::FAN_REPORT_PIDFD) && self.contains(Self::FAN_REPORT_TID) {
            return Err(SysError::EINVAL);
        }

        Ok(())
    }
}

bitflags! {
    // fanotify mark flags
    pub struct FanotifyMarkFlags: u32 {
        // Primary operation flags (mutually exclusive)
        const FAN_MARK_ADD = 0x00000001;
        const FAN_MARK_REMOVE = 0x00000002;
        const FAN_MARK_FLUSH = 0x00000080;
        
        // Additional flags
        const FAN_MARK_DONT_FOLLOW = 0x00000004;
        const FAN_MARK_ONLYDIR = 0x00000008;
        // const FAN_MARK_MOUNT = 0x00000010;
        // const FAN_MARK_FILESYSTEM = 0x000000100;
        const FAN_MARK_IGNORED_MASK = 0x00000020;
        const FAN_MARK_IGNORE = 0x00000400;
        const FAN_MARK_IGNORED_SURV_MODIFY = 0x00000040;
        const FAN_MARK_EVICTABLE = 0x00000200;
    }
}

impl FanotifyMarkFlags {
    pub fn is_valid(&self) -> Result<(), SysError> {
        // the must contain flags
        let op = *self & (Self::FAN_MARK_ADD | Self::FAN_MARK_REMOVE | Self::FAN_MARK_FLUSH);
        if op.bits().count_ones() != 1 {
            return Err(SysError::EINVAL)
        } 
        Ok(())
    }
}
