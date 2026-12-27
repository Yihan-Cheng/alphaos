// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::string::ToString;

use crate::fs::tmpfs::inode::InodeContent;


pub struct Maps;

impl InodeContent for Maps {
    fn serialize(&self) -> alloc::string::String {
        "".to_string()
    }
}