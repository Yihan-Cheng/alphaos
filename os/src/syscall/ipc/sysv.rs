// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use core::ops::Deref;

use alloc::task;
use hal::{addr::{VirtAddr, VirtAddrHal, VirtPageNumHal}, constant::{Constant, ConstantsHal}, pagetable::MapPerm};

use crate::{ipc::sysv::{self, ShmStat, IPC_PRIVATE}, mm::{vm::{MapFlags, UserVmFile, UserVmSpaceHal}, UserPtrRaw}, syscall::{mm::MmapFlags, SysError, SysResult}, task::current_task};

bitflags! {
    struct ShmAtFlags: i32 {
        /// Attach the segment for read-only access.If this flag is not specified,
        /// the segment is attached for read and write access, and the process
        /// must have read and write permission for the segment.
        const SHM_RDONLY = 0x1000;
        /// round attach address to SHMLBA boundary
        const SHM_RND = 0x2000;
        /// Allow the contents of the segment to be executed.
        const SHM_EXEC = 0x8000;
    }
}

const IPC_RMID: i32 = 0;
const IPC_SET: i32 = 1;
// Copy information from the kernel data structure associated with `shmid`
// into the shmid_ds structure pointed to by buf.
const IPC_STAT: i32 = 2;

pub fn sys_shmget(key: i32, size: usize, shmflg: i32) -> SysResult {
    let task = current_task().unwrap();
    let owner = (task.euid() as u32, task.egid() as u32);
    Ok(sysv::SHM_MANAGER.get_or_create(key, size, shmflg, task.pid(), owner)? as isize)
}

pub fn sys_shmat(shmid: i32, mut shmaddr: VirtAddr, shmflg: i32) -> SysResult {
    let shmflg = ShmAtFlags::from_bits_truncate(shmflg);
    log::info!("[sys_shmat] {shmid} {shmaddr:?} {:?}", shmflg);

    if shmaddr.page_offset() != 0 && !shmflg.contains(ShmAtFlags::SHM_RND) {
        return Err(SysError::EINVAL);
    }
    shmaddr = shmaddr.floor().start_addr();
    let mut perm = MapPerm::U | MapPerm::R | MapPerm::W;
    if shmflg.contains(ShmAtFlags::SHM_EXEC) {
        perm.insert(MapPerm::X);
    }
    if shmflg.contains(ShmAtFlags::SHM_RDONLY) {
        perm.remove(MapPerm::W);
    }
    if let Some(shm) = sysv::SHM_MANAGER.get(shmid) {
        let task = current_task().unwrap();
        let size = {
            let ds = shm.shmid_ds.lock();
            let needed = if shmflg.contains(ShmAtFlags::SHM_RDONLY) { 4 } else { 6 }
                | if shmflg.contains(ShmAtFlags::SHM_EXEC) { 1 } else { 0 };
            if !ds.may_read_write(task.euid() as u32, task.egid() as u32, needed) {
                return Err(SysError::EACCES);
            }
            ds.segsz
        };
        let mut vm = task.get_vm_space().lock();
        let mut flags = MmapFlags::MAP_SHARED;
        if shmaddr.0 != 0 {
            let end = shmaddr.0.checked_add(size).ok_or(SysError::EINVAL)?;
            let range = Constant::USER_ADDR_SPACE;
            if shmaddr.0 < range.start || end > range.end {
                return Err(SysError::EINVAL);
            }
            flags |= MmapFlags::MAP_FIXED;
        }
        let ret = vm.alloc_anon_area(
            shmaddr, size, perm,
            flags,
            Some(shm.clone())
        )?;
        shm.shmid_ds.lock().attach(task.pid());
        log::info!("[sys_shmat] success: {:?}", ret);
        return Ok(ret.0 as isize)
    } else {
        return Err(SysError::EINVAL);
    }
}

pub fn sys_shmdt(shmaddr: VirtAddr) -> SysResult {
    log::info!("[sys_shmdt] {:?}", shmaddr);
    if shmaddr.page_offset() != 0 {
        // shmaddr is not aligned on a page boundary
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let mut vm_space = task.get_vm_space().lock();
    if let Some(vma) = vm_space.get_area_ref(shmaddr) {
        if let UserVmFile::Shm(shm) = vma.file.clone() {
            assert!(vma.map_flags.contains(MapFlags::SHARED));
            if vma.range_va.start != shmaddr || shm.shmid_ds.lock().nattch == 0 {
                return Err(SysError::EINVAL);
            }
            let len = vma.range_va.end.0 - vma.range_va.start.0;
            vm_space.unmap(shmaddr, len)?;
            shm.shmid_ds.lock().detach(task.pid());
            return Ok(0);
        } else {
            return Err(SysError::EINVAL);
        }
    } else {
        return Err(SysError::EINVAL);
    }
}

pub fn sys_shmctl(shmid: i32, op: i32, shmid_ds: UserPtrRaw<ShmStat>) -> SysResult {
    const SHM_LOCK: i32 = 11;
    const SHM_UNLOCK: i32 = 12;
    let task = current_task().unwrap();
    let uid = task.euid() as u32;
    let gid = task.egid() as u32;
    if op == IPC_RMID {
        sysv::SHM_MANAGER.remove(shmid, uid)?;
        return Ok(0);
    }
    let shm = sysv::SHM_MANAGER.get(shmid).ok_or(SysError::EINVAL)?;
    match op {
        IPC_STAT => {
            let stat = {
                let ds = shm.shmid_ds.lock();
                if !ds.may_read_write(uid, gid, 4) {
                    return Err(SysError::EACCES);
                }
                ds.stat()
            };
            shmid_ds.ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?.write(stat);
            Ok(0)
        }
        IPC_SET => {
            if !shm.shmid_ds.lock().may_control(uid) {
                return Err(SysError::EPERM);
            }
            let stat = *shmid_ds.ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?.to_ref();
            let mut ds = shm.shmid_ds.lock();
            if !ds.may_control(uid) {
                return Err(SysError::EPERM);
            }
            ds.set_permissions(stat);
            Ok(0)
        }
        SHM_LOCK | SHM_UNLOCK => {
            if !shm.shmid_ds.lock().may_control(uid) {
                return Err(SysError::EPERM);
            }
            Err(SysError::EOPNOTSUPP)
        }
        _ => Err(SysError::EINVAL),
    }
}
