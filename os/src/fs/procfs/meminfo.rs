use alloc::string::String;
use hal::constant::{Constant, ConstantsHal};

use crate::{fs::tmpfs::inode::InodeContent, mm::allocator::frame_counts};

pub struct MemInfo;

impl InodeContent for MemInfo {
    fn serialize(&self) -> String {
        let (total, free) = frame_counts();
        let page_kib = Constant::PAGE_SIZE / 1024;
        alloc::format!(
            "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
            total * page_kib, free * page_kib, free * page_kib
        )
    }
}
