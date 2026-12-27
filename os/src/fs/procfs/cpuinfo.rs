// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::string::String;
use core::fmt::Write;

use crate::fs::tmpfs::inode::InodeContent;


pub struct CpuInfo;

impl CpuInfo {
    pub const fn new() -> Self {
        Self {}
    }
}

impl InodeContent for CpuInfo {
    fn serialize(&self) -> String {
        let online = crate::processor::processor::online_processor_mask();
        let mut result = String::new();
        #[cfg(target_arch = "riscv64")]
        let architecture = "RISC-V 64";
        #[cfg(target_arch = "loongarch64")]
        let architecture = "LoongArch 64";
        for cpu in 0..hal::board::MAX_PROCESSORS {
            if online & (1 << cpu) != 0 {
                writeln!(result, "processor\t: {cpu}\nmodel name\t: {architecture}\n").unwrap();
            }
        }
        result
    }
}
