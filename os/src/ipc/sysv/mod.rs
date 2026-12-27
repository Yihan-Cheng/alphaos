// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
pub mod msg;
mod shm;

pub use shm::{ShmObj, SHM_MANAGER, ShmStat};

/// ipc private
pub const IPC_PRIVATE: i32 = 0;

#[repr(C)]
#[derive(Default, Clone, Copy, Debug)]
pub struct IpcPerm {
    key: i32,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
    mode: u32,
    seq: u32,
    pad: u32,
    reserved: [u64; 2],
}
