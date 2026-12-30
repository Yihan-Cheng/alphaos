// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! /proc/mounts file

use alloc::{string::String, sync::{Arc, Weak}};
use crate::{fs::{tmpfs::inode::InodeContent, SuperBlock, FS_MANAGER}, sync::mutex::SpinNoIrqLock};

use alloc::{collections::BTreeMap, format};

use crate::fs::vfs::{bind, fstype::MountFlags};

static DYNAMIC: SpinNoIrqLock<BTreeMap<i32, Weak<dyn SuperBlock>>> =
    SpinNoIrqLock::new(BTreeMap::new());

pub fn mounted(sb: &Arc<dyn SuperBlock>) {
    DYNAMIC.lock().insert(sb.inner().filesystem_id()[0], Arc::downgrade(sb));
}

pub fn unmounted(sb: &Arc<dyn SuperBlock>) {
    DYNAMIC.lock().remove(&sb.inner().filesystem_id()[0]);
}

pub struct MountInfo;

impl MountInfo {
    pub fn new() -> Self { Self }
}

impl InodeContent for MountInfo {
    fn serialize(&self) -> String {
        list_mounts()
    }
}

pub fn list_mounts() -> String {
    let mut mounts = String::new();
    for fs in FS_MANAGER.lock().values() {
        for (path, sb) in fs.inner().supers.lock().iter() {
            append_mount(&mut mounts, path, fs.name(), sb.inner().mount_flags());
        }
    }
    for sb in DYNAMIC.lock().values() {
        if let Some(sb) = sb.upgrade() {
            if let Some(fs) = sb.inner().fs_type.upgrade() {
                append_mount(&mut mounts, &sb.root().path(), fs.name(), sb.inner().mount_flags());
            }
        }
    }
    for root in bind::snapshot() {
        if let Some(inode) = root.inode() {
            if let Some(sb) = inode.inode_inner().super_block.as_ref().and_then(Weak::upgrade) {
                if let Some(fs) = sb.inner().fs_type.upgrade() {
                    append_mount(&mut mounts, &root.path(), fs.name(), sb.inner().mount_flags());
                }
            }
        }
    }
    mounts
}

fn append_mount(result: &mut String, path: &str, fs: &str, flags: MountFlags) {
    let path = path.replace('\\', "\\134").replace(' ', "\\040").replace('\t', "\\011").replace('\n', "\\012");
    let access = if flags.contains(MountFlags::MS_RDONLY) { "ro" } else { "rw" };
    result.push_str(&format!("{fs} {path} {fs} {access} 0 0\n"));
}
