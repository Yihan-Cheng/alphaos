//! Opaque file identity for filesystems whose inodes live for one mount.
use alloc::sync::Arc;

use crate::{
    fs::{vfs::{Dentry, Inode}, AtFlags},
    mm::UserPtrRaw,
    syscall::{at_helper, SysError, SysResult},
    task::current_task,
};

const AT_HANDLE_FID: i32 = 0x200;
const HANDLE_BYTES: u32 = 8;
const HANDLE_TYPE: i32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileHandle {
    pub filesystem_id: [i32; 2],
    inode: u64,
}

impl FileHandle {
    pub fn of(dentry: &Arc<dyn Dentry>) -> Result<Self, SysError> {
        if dentry.is_negative() {
            return Err(SysError::ENOENT);
        }
        let inode = dentry.inode().ok_or(SysError::ENOENT)?;
        Self::from_inode(inode.as_ref())
    }

    pub fn from_inode(inode: &dyn Inode) -> Result<Self, SysError> {
        let inner = inode.inode_inner();
        let superblock = inner.super_block.as_ref().and_then(|sb| sb.upgrade()).ok_or(SysError::EOPNOTSUPP)?;
        let filesystem = superblock.inner().fs_type.upgrade().ok_or(SysError::EOPNOTSUPP)?;
        let identity = if filesystem.name() == "tmpfs" {
            inner.ino as u64
        } else {
            inode.downcast_ref::<crate::fs::ext4::Ext4Inode>()
                .and_then(|ext| ext.persistent_id()).ok_or(SysError::EOPNOTSUPP)?
        };
        Ok(Self { filesystem_id: superblock.inner().filesystem_id(), inode: identity })
    }

    pub fn encoded(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(&HANDLE_BYTES.to_ne_bytes());
        bytes[4..8].copy_from_slice(&HANDLE_TYPE.to_ne_bytes());
        bytes[8..].copy_from_slice(&self.inode.to_ne_bytes());
        bytes
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HandleHeader {
    bytes: u32,
    kind: i32,
}

pub fn sys_name_to_handle_at(
    dirfd: isize, path: *const u8, raw_handle: usize, mount_id: usize, flags: i32,
) -> SysResult {
    let path_flags = AtFlags::AT_EMPTY_PATH | AtFlags::AT_SYMLINK_FOLLOW;
    if flags & !(path_flags.bits() | AT_HANDLE_FID) != 0 {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let mut lookup = AtFlags::from_bits_truncate(flags) & path_flags;
    if !lookup.contains(AtFlags::AT_SYMLINK_FOLLOW) {
        lookup |= AtFlags::AT_SYMLINK_NOFOLLOW;
    }
    let dentry = at_helper(task.clone(), dirfd, path, lookup)?;
    if flags & AT_HANDLE_FID == 0 {
        // These identities are not open_by_handle_at capabilities.
        return Err(SysError::EOPNOTSUPP);
    }
    let identity = FileHandle::of(&dentry)?;
    let mut vm = task.get_vm_space().lock();
    let handle = UserPtrRaw::new(raw_handle as *mut HandleHeader)
        .ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
    let capacity = handle.to_ref().bytes;
    if capacity < HANDLE_BYTES {
        handle.write(HandleHeader { bytes: HANDLE_BYTES, kind: 0 });
        return Err(SysError::EOVERFLOW);
    }
    let output = UserPtrRaw::new(raw_handle as *mut [u8; 16])
        .ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
    let mount = UserPtrRaw::new(mount_id as *mut i32)
        .ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
    output.write(identity.encoded());
    mount.write(identity.filesystem_id[0]);
    Ok(0)
}
