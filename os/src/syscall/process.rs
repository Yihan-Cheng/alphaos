// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Design comparison: StarryX 3a3971c (wait and exit).
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
//! process related syscall

use core::ops::{Add, DerefMut};
use core::ptr::null;
use core::sync::atomic::Ordering;
use crate::config::PAGE_SIZE;
use crate::fs::utils::FileReader;
use crate::fs::AtFlags;
use crate::fs::{
    vfs::file::open_file,
    OpenFlags,
};
use crate::mm::UserPtrRaw;
use crate::processor::context::SumGuard;
use crate::syscall::at_helper1;
use crate::task::schedule::spawn_user_task;
use crate::task::INITPROC;
use crate::task::manager::{TaskManager, PROCESS_GROUP_MANAGER, TASK_MANAGER};
use crate::processor::processor::{current_processor, current_task, current_trap_cx, current_user_token, PROCESSORS};
use crate::signal::{LinuxSigInfo, SigInfo, SigSet, SIGCHLD, SIGKILL};
use crate::timer::get_current_time_duration;
use crate::utils::{suspend_now, user_path_to_string};
use alloc::string::ToString;
use alloc::{sync::Arc, vec::Vec, string::String};
use crate::task::task::TaskControlBlock;
use fatfs::warn;
use hal::addr::{PhysAddrHal, PhysPageNumHal, VirtAddr};
use hal::instruction::{Instruction, InstructionHal};
use hal::pagetable::PageTableHal;
use hal::println;
use hal::trap::{TrapContext, TrapContextHal};
use lwext4_rust::bindings::EINVAL;
use crate::mm::vm::{KernVmSpaceHal, UserVmSpaceHal};
use log::info;

use super::{SysResult,SysError};

bitflags! {
    /// Defined in <bits/sched.h>
    pub struct CloneFlags: u64 {
        /// Set if VM shared between processes.
        const VM = 0x0000100;
        /// Set if fs info shared between processes.
        const FS = 0x0000200;
        /// Set if open files shared between processes.
        const FILES = 0x0000400;
        /// Set if signal handlers shared.
        const SIGHAND = 0x00000800;
        /// Set if a pidfd should be placed in parent.
        const PIDFD = 0x00001000;
        /// Set if the parent wants the child to wake it up on mm_release
        const VFORK = 0x00004000;
        /// Set if we want to have the same parent as the cloner.
        const PARENT = 0x00008000;
        /// Set to add to same thread group.
        const THREAD = 0x00010000;
        /// Set to shared SVID SEM_UNDO semantics.
        const SYSVSEM = 0x00040000;
        /// Set TLS info.
        const SETTLS = 0x00080000;
        /// Store TID in userlevel buffer before MM copy.
        const PARENT_SETTID = 0x00100000;
        /// Register exit futex and memory location to clear.
        const CHILD_CLEARTID = 0x00200000;
        /// Store TID in userlevel buffer in the child.
        const CHILD_SETTID = 0x01000000;
        /// Create clone detached.
        const DETACHED = 0x00400000;
        /// Set if the tracing process can't
        const UNTRACED = 0x00800000;
        /// New cgroup namespace.
        const NEWCGROUP = 0x02000000;
        /// New utsname group.
        const NEWUTS = 0x04000000;
        /// New ipcs.
        const NEWIPC = 0x08000000;
        /// New user namespace.
        const NEWUSER = 0x10000000;
        /// New pid namespace.
        const NEWPID = 0x20000000;
        /// New network namespace.
        const NEWNET = 0x40000000;
        /// Clone I/O context.
        const IO = 0x80000000 ;
        /// CLone_legacy_flag
        const LEGACY_FLAGS = 0xffffffff ;
    }
}

bitflags! {
    /// Defined in <bits/waitflags.h>.
    pub struct WaitOptions: i32 {
        /// Don't block waiting.
        const WNOHANG = 0x00000001;
        /// Report status of stopped children.
        const WUNTRACED = 0x00000002;
        const WEXITED = 0x00000004;
        /// Report continued child.
        const WCONTINUED = 0x00000008;
        const WNOWAIT = 0x01000000;
    }
}
#[derive(Clone, Copy)]
enum ChildSelector {
    Any,
    Pid(usize),
    Group(usize),
}

impl ChildSelector {
    fn matches(self, child: &TaskControlBlock) -> bool {
        match self {
            Self::Any => true,
            Self::Pid(pid) => child.tid() == pid,
            Self::Group(group) => child.pgid() == group,
        }
    }
}

struct ChildEvent {
    wait_status: usize,
    code: i32,
    status: i32,
}

impl ChildEvent {
    fn exit(wait_status: usize) -> Self {
        let signal = wait_status & 0x7f;
        let (code, status) = if signal == 0 {
            (SigInfo::CLD_EXITED, (wait_status >> 8) as i32)
        } else if wait_status & 0x80 != 0 {
            (SigInfo::CLD_DUMPED, signal as i32)
        } else {
            (SigInfo::CLD_KILLED, signal as i32)
        };
        Self { wait_status, code, status }
    }

    fn job_change(event: usize, options: WaitOptions) -> Option<Self> {
        match event {
            0 => None,
            0xffff if options.contains(WaitOptions::WCONTINUED) => Some(Self {
                wait_status: 0xffff,
                code: SigInfo::CLD_CONTINUED,
                status: crate::signal::SIGCONT as i32,
            }),
            0xffff => None,
            signal if options.contains(WaitOptions::WUNTRACED) => Some(Self {
                wait_status: (signal << 8) | 0x7f,
                code: SigInfo::CLD_STOPPED,
                status: signal as i32,
            }),
            _ => None,
        }
    }
}

async fn wait_child(
    task: &TaskControlBlock,
    selector: ChildSelector,
    options: WaitOptions,
    mut write_result: impl FnMut(Option<(&Arc<TaskControlBlock>, ChildEvent)>) -> Result<(), SysError>,
) -> SysResult {
    use core::{future::poll_fn, task::Poll};

    // The outer wait syscall owns a strong reference through completion.
    let mask = task.with_sig_manager(|manager| !manager.blocked_sigs);
    task.set_interruptable();
    task.set_wake_up_sigs(mask);

    let result = poll_fn(|cx| {
        // Register before scanning. An event published during the scan queues a repoll.
        if !options.contains(WaitOptions::WNOHANG) {
            task.child_waiters.lock().insert(task.tid(), cx.waker());
        }
        let mut children = task.children();
        let mut matched = false;

        let candidates = match selector {
            ChildSelector::Pid(pid) => children.range(pid..=pid),
            _ => children.range(..),
        };
        for (_, child) in candidates.filter(|(_, child)| selector.matches(child)) {
            matched = true;
            let mut group = child.thread_group.lock();
            if child.is_zombie() && group.get_alive() == 0 {
                if !options.contains(WaitOptions::WEXITED) {
                    continue;
                }
                write_result(Some((child, ChildEvent::exit(group.group_exit_code))))?;
                let tid = child.tid();
                if !options.contains(WaitOptions::WNOWAIT) {
                    task.time_recorder().update_child_time(child.time_recorder().time_pair());
                    if group.only_member(tid) {
                        // The children map already pins the leader.
                        TASK_MANAGER.remove_task(tid);
                    } else {
                        for thread in group.iter() {
                            TASK_MANAGER.remove_task(thread.tid());
                        }
                    }
                    group.clear();
                    drop(group);
                    let child = children.remove(&tid).unwrap();
                    PROCESS_GROUP_MANAGER.remove(&child);
                }
                return Poll::Ready(Ok(tid as isize));
            }
            drop(group);

            let job_event = child.wait_job_event.load(Ordering::Acquire);
            if let Some(event) = ChildEvent::job_change(job_event, options) {
                write_result(Some((child, event)))?;
                if !options.contains(WaitOptions::WNOWAIT) {
                    let _ = child.wait_job_event.compare_exchange(job_event, 0, Ordering::AcqRel, Ordering::Acquire);
                }
                return Poll::Ready(Ok(child.tid() as isize));
            }
        }

        if !matched {
            return Poll::Ready(Err(SysError::ECHILD));
        }
        if options.contains(WaitOptions::WNOHANG) {
            write_result(None)?;
            return Poll::Ready(Ok(0));
        }
        drop(children);
        let interrupted = task.with_sig_manager(|manager| {
            manager.check_pending_flag(!(manager.blocked_sigs | manager.ignored_sets()))
        });
        if interrupted {
            Poll::Ready(Err(SysError::EINTR))
        } else {
            Poll::Pending
        }
    }).await;
    if !options.contains(WaitOptions::WNOHANG) {
        task.child_waiters.lock().remove(&task.tid());
    }
    task.set_running();
    result
}

fn write_wait_usage(task: &TaskControlBlock, child: &TaskControlBlock, usage: usize) -> Result<(), SysError> {
    if usage != 0 {
        let (user, system) = child.time_recorder().time_pair();
        let data = super::misc::Rusage {
            ru_utime: user.into(),
            ru_stime: system.into(),
            ..Default::default()
        };
        UserPtrRaw::new(usage as *mut super::misc::Rusage)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?
            .write(data);
    }
    Ok(())
}

pub async fn sys_waitpid(pid: i32, status: usize, options: i32, usage: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let options = WaitOptions::from_bits(options).ok_or(SysError::EINVAL)?;
    if options.intersects(WaitOptions::WEXITED | WaitOptions::WNOWAIT) {
        return Err(SysError::EINVAL);
    }
    let selector = match pid {
        -1 => ChildSelector::Any,
        0 => ChildSelector::Group(task.pgid()),
        pid if pid > 0 => ChildSelector::Pid(pid as usize),
        pid => ChildSelector::Group(pid.unsigned_abs() as usize),
    };
    wait_child(&task, selector, options | WaitOptions::WEXITED, |result| {
        if let Some((child, event)) = result {
            write_wait_usage(&task, child, usage)?;
            if status != 0 {
                UserPtrRaw::new(status as *mut i32)
                    .ensure_write(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?
                    .write(event.wait_status as i32);
            }
        }
        Ok(())
    }).await
}

pub async fn sys_waitid(which: i32, id: i32, info: usize, options: i32, usage: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let options = WaitOptions::from_bits(options).ok_or(SysError::EINVAL)?;
    if !options.intersects(WaitOptions::WEXITED | WaitOptions::WUNTRACED | WaitOptions::WCONTINUED) {
        return Err(SysError::EINVAL);
    }
    let selector = match which {
        0 => ChildSelector::Any,
        1 if id > 0 => ChildSelector::Pid(id as usize),
        2 if id == 0 => ChildSelector::Group(task.pgid()),
        2 if id > 0 => ChildSelector::Group(id as usize),
        _ => return Err(SysError::EINVAL),
    };
    wait_child(&task, selector, options, |result| {
        let mut data = LinuxSigInfo::default();
        if let Some((child, event)) = result {
            write_wait_usage(&task, child, usage)?;
            data.si_signo = SIGCHLD as i32;
            data.si_code = event.code;
            // The union starts at byte 16 on the two LP64 targets.
            data._pad[1] = child.tid() as i32;
            data._pad[2] = child.ruid();
            data._pad[3] = event.status;
        }
        if info != 0 {
            UserPtrRaw::new(info as *mut LinuxSigInfo)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?
                .write(data);
        }
        Ok(())
    }).await?;
    Ok(0)
}
/// get the pid of the current process
pub fn sys_getpid() -> SysResult {
    // log::info!("[sys_getpid]: in get pid");
    Ok(current_task().unwrap().pid() as isize)
}
/// get the tid of the current thread
pub fn sys_gettid() -> SysResult {
    Ok(current_task().unwrap().tid() as isize)
}

pub fn sys_setuid(uid: i32) -> SysResult {
    let task = current_task().unwrap();
    if uid == -1 {
        return Err(SysError::EINVAL);
    }
    if task.euid() == 0 {
        task.set_ruid(uid);
        task.set_suid(uid);
    } else if uid != task.ruid() && uid != task.suid() {
        return Err(SysError::EPERM);
    }
    task.set_euid(uid);
    Ok(0)
}

pub fn sys_setgid(gid: i32) -> SysResult {
    let task = current_task().unwrap();
    if gid == -1 {
        return Err(SysError::EINVAL);
    }
    if task.euid() == 0 {
        task.set_rgid(gid);
        task.set_sgid(gid);
    } else if gid != task.rgid() && gid != task.sgid() {
        return Err(SysError::EPERM);
    }
    task.set_egid(gid);
    Ok(0)
}

fn allowed_ids(real: i32, effective: i32, saved: i32, requested: [i32; 3]) -> bool {
    requested.iter().all(|id| [-1, real, effective, saved].contains(id))
}

pub fn sys_setresgid(rgid: i32, egid: i32, sgid: i32) -> SysResult {
    let task = current_task().unwrap();
    if task.euid() != 0 && !allowed_ids(task.rgid(), task.egid(), task.sgid(), [rgid, egid, sgid]) {
        return Err(SysError::EPERM);
    }
    if rgid != -1 {
        task.set_rgid(rgid);
    }
    if egid != -1 {
        task.set_egid(egid);
    }
    if sgid != -1 {
        task.set_sgid(sgid);
    }
    Ok(0)
}

pub fn sys_setregid(rgid: i32, egid: i32) -> SysResult {
    let task = current_task().unwrap();
    let old_rgid = task.rgid();
    let old_egid = task.egid();
    if task.euid() != 0 && (![-1, old_rgid, old_egid].contains(&rgid)
        || !allowed_ids(old_rgid, old_egid, task.sgid(), [egid, -1, -1]))
    {
        return Err(SysError::EPERM);
    }
    if rgid != -1 {
        task.set_rgid(rgid);
    }
    if egid != -1 {
        task.set_egid(egid);
    }
    if rgid != -1 || (egid != -1 && egid != old_rgid) {
        task.set_sgid(task.egid());
    }
    Ok(0)
}

pub fn sys_setresuid(ruid: i32, euid: i32, suid: i32) -> SysResult {
    let task = current_task().unwrap();
    if task.euid() != 0 && !allowed_ids(task.ruid(), task.euid(), task.suid(), [ruid, euid, suid]) {
        return Err(SysError::EPERM);
    }
    if ruid != -1 {
        task.set_ruid(ruid);
    }
    if euid != -1 {
        task.set_euid(euid);
    }
    if suid != -1 {
        task.set_suid(suid);
    }
    Ok(0)
}

pub fn sys_setreuid(ruid: i32, euid: i32) -> SysResult {
    let task = current_task().unwrap();
    let old_ruid = task.ruid();
    let old_euid = task.euid();
    if old_euid != 0 && (![-1, old_ruid, old_euid].contains(&ruid)
        || !allowed_ids(old_ruid, old_euid, task.suid(), [euid, -1, -1]))
    {
        return Err(SysError::EPERM);
    }
    if ruid != -1 {
        task.set_ruid(ruid);
    }
    if euid != -1 {
        task.set_euid(euid);
    }
    if ruid != -1 || (euid != -1 && euid != old_ruid) {
        task.set_suid(task.euid());
    }
    Ok(0)
}

pub fn sys_getresuid(ruid_ptr: usize, euid_ptr: usize, suid_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let ruid_ptr = UserPtrRaw::new(ruid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    ruid_ptr.write(task.ruid());
    let euid_ptr = UserPtrRaw::new(euid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    euid_ptr.write(task.euid());
    let suid_ptr = UserPtrRaw::new(suid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    suid_ptr.write(task.suid());
    Ok(0)
}

pub fn sys_getresgid(rgid_ptr: usize, egid_ptr: usize, sgid_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let rgid_ptr = UserPtrRaw::new(rgid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    rgid_ptr.write(task.rgid());
    let egid_ptr = UserPtrRaw::new(egid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    egid_ptr.write(task.egid());
    let sgid_ptr = UserPtrRaw::new(sgid_ptr as *mut i32)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    sgid_ptr.write(task.sgid());
    Ok(0)
}

/// exit the current process with the given exit code
pub fn sys_exit(exit_code: i32) -> SysResult {
    let task = current_task().unwrap();
    log::debug!("[sys_exit] task {} exited with exit code {}", task.tid(), exit_code);
    task.do_exit((exit_code as usize & 0xFF) << 8);
    Ok(0)
}

/// syscall: set tid address
/// set_tid_address() always returns the caller's thread ID.
/// set_tid_address() always succeeds.
pub fn sys_set_tid_address(tid_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    log::debug!("set task {} tid address: {tid_ptr:#x}", task.tid());
    task.tid_address().clear_child_tid = Some(tid_ptr);
    Ok(task.tid() as isize)
}

/// fork a new process
pub fn sys_fork() -> isize {
    let current_task = current_task().unwrap();
    let new_task = current_task.prepare_fork(CloneFlags { bits: 0 });
    //info!("complete sys_fork, new_task = {:}",new_task.pid() );
    let new_pid = new_task.pid();
    // modify trap context of new_task, because it returns immediately after switching
    let trap_cx = new_task.get_trap_cx();
    // we do not have to move to next instruction since we have done it before
    // for child process, fork returns 0
    trap_cx.set_arg_nth(0, 0);
    //info!("sys_fork: new_pid = {},user_sp = {:#x}", new_pid,trap_cx.x[2]);
    current_task.publish_fork(&new_task);
    spawn_user_task(new_task);
    //info!("sys_fork: complete, new_pid = {}", new_pid);
    new_pid as isize
}

// Both ABIs have the same copyout contract, but pass TLS and child_tid
// in different registers. Do not publish a task before checking both
// destinations in their respective address spaces.
#[cfg(target_arch="riscv64")]
pub fn sys_clone_sync(flags: u64, stack: VirtAddr, parent_tid: VirtAddr, tls: VirtAddr, child_tid: VirtAddr) -> SysResult {
    clone_task(flags, stack, parent_tid, child_tid, tls)
}

#[inline]
fn clone_task(flags: u64, stack: VirtAddr, parent_tid: VirtAddr, child_tid: VirtAddr, tls: VirtAddr) -> SysResult {
    let flags = CloneFlags::from_bits_truncate(flags & !0xff);
    let task = current_task().unwrap();
    let child = task.prepare_fork(flags);
    let tid = child.tid();
    child.get_trap_cx().set_ret_nth(0, 0);
    if stack.0 != 0 {
        *child.get_trap_cx().sp() = stack.0;
    }
    if flags.intersects(CloneFlags::PARENT_SETTID | CloneFlags::CHILD_SETTID) {
        // Fork may have just revoked write access. Resolve COW after
        // cloning, while holding the VM lock until the final store.
        let mut vm = task.get_vm_space().lock();
        let _sum = SumGuard::new();
        if flags.contains(CloneFlags::PARENT_SETTID) {
            if parent_tid.0 == 0 || parent_tid.0 & 3 != 0 {
                return Err(SysError::EFAULT);
            }
            // Thread libraries commonly point parent_tid into fresh TLS.
            // Check that one aligned word without evicting the VM's saved
            // write ranges for the caller's stack. No translation or alias
            // is retained. The same lock covers the eventual user store.
            #[cfg(not(feature = "smp"))]
            let resident = flags.contains(CloneFlags::VM)
                && vm.resident_buffer(parent_tid.0, size_of::<u32>(), true).is_some();
            #[cfg(feature = "smp")]
            let resident = false;
            if !resident {
                // Includes COW, lazy faults, missing access or dirty bits
                // and non-leaf mappings. No TID has been published yet.
                vm.ensure_write_page(parent_tid.0).map_err(|_| SysError::EFAULT)?;
            }
        }
        if flags.contains(CloneFlags::CHILD_SETTID) {
            if child_tid.0 == 0 || child_tid.0 & 3 != 0 {
                return Err(SysError::EFAULT);
            }
            if flags.contains(CloneFlags::VM) {
                vm.ensure_write_page(child_tid.0).map_err(|_| SysError::EFAULT)?;
                // SAFETY: the aligned u32 fits one checked page in
                // this shared VM. Keep its lock through the store.
                unsafe { (child_tid.0 as *mut u32).write(tid as u32); }
            } else {
                // The current page table is still the parent's. Use the
                // detached child's own resolved page through the direct
                // mapping. An aligned u32 cannot cross the page boundary.
                let mut child_vm = child.get_vm_space().lock();
                child_vm.ensure_write_page(child_tid.0)
                    .map_err(|_| SysError::EFAULT)?;
                let addr = child_vm.translate_va(child_tid).ok_or(SysError::EFAULT)?;
                unsafe { addr.get_ptr::<u32>().write(tid as u32); }
            }
        }
        if flags.contains(CloneFlags::PARENT_SETTID) {
            // SAFETY: the aligned parent word was checked above and
            // remains locked. Both destinations have now succeeded.
            unsafe { (parent_tid.0 as *mut u32).write(tid as u32); }
        }
    }
    if flags.contains(CloneFlags::CHILD_CLEARTID) {
        child.tid_address().clear_child_tid = Some(child_tid.0);
    }
    if flags.contains(CloneFlags::SETTLS) {
        *child.get_trap_cx().tp() = tls.0;
    }
    task.publish_fork(&child);
    spawn_user_task(child);
    Ok(tid as isize)
}

/// clone a new process/thread/ using clone flags
#[cfg(target_arch="riscv64")]
pub async fn sys_clone(flags: u64, stack: VirtAddr, parent_tid: VirtAddr, tls: VirtAddr, child_tid: VirtAddr) -> SysResult {
    let res = sys_clone_sync(flags, stack, parent_tid, tls, child_tid)?;
    if CloneFlags::from_bits_truncate(flags & !0xff).contains(CloneFlags::VFORK) {
        suspend_now().await;
    }
    Ok(res)
}

#[cfg(target_arch="loongarch64")]
pub fn sys_clone_sync(flags: u64, stack: VirtAddr, parent_tid: VirtAddr, child_tid: VirtAddr, tls: VirtAddr) -> SysResult {
    clone_task(flags, stack, parent_tid, child_tid, tls)
}

/// clone a new process/thread/ using clone flags
#[cfg(target_arch="loongarch64")]
pub async fn sys_clone(flags: u64, stack: VirtAddr, parent_tid: VirtAddr, child_tid: VirtAddr, tls: VirtAddr) -> SysResult {
    let res = sys_clone_sync(flags, stack, parent_tid, child_tid, tls)?;
    if CloneFlags::from_bits_truncate(flags & !0xff).contains(CloneFlags::VFORK) {
        suspend_now().await;
    }
    Ok(res)
}

/// execve() executes the program referred to by pathname.  This
/// causes the program that is currently being run by the calling
/// process to be replaced with a new program, with newly initialized
/// stack, heap, and (initialized and uninitialized) data segments.
/// more details, see: https://man7.org/linux/man-pages/man2/execve.2.html
pub async fn sys_execve(pathname: usize, argv: usize, envp: usize) -> SysResult {
    crate::fs::page::cache::reclaim_disk_cache_if_low();
    let task = current_task().unwrap();
    let path = user_path_to_string(
            UserPtrRaw::new(pathname as *const u8), 
            &mut task.get_vm_space().lock()
        )?;
    // Limit aggregate strings and pointer slots before allocating the new stack.
    const EXEC_VECTOR_BYTES: usize = 128 * 1024;
    let mut bytes_left = EXEC_VECTOR_BYTES;
    let mut argv_vec = read_exec_vector(task, argv, &mut bytes_left)?;
    let envp_vec = read_exec_vector(task, envp, &mut bytes_left)?;

    use xmas_elf::reader::Reader;
    const MAX_INTERPRETERS: usize = 4;
    const HEADER_BYTES: usize = 256;
    let mut executable = path;
    for depth in 0..=MAX_INTERPRETERS {
        let dentry = at_helper1(task.clone(), AtFlags::AT_FDCWD.bits() as isize,
                                &executable, AtFlags::empty())?;
        let inode = dentry.inode().ok_or(SysError::ENOENT)?;
        if inode.inode_type() != crate::fs::vfs::inode::InodeMode::FILE {
            return Err(SysError::EACCES);
        }
        let file = dentry.open(OpenFlags::empty()).ok_or(SysError::EACCES)?;
        let reader = FileReader::new(file.clone()).map_err(|_| SysError::ENOEXEC)?;
        let prefix = reader.read(0, reader.len().min(HEADER_BYTES));
        let (interpreter, argument) = if prefix.starts_with(b"#!") {
            let end = prefix.iter().position(|&b| b == b'\n' || b == 0)
                .unwrap_or(prefix.len());
            let line = core::str::from_utf8(&prefix[2..end]).map_err(|_| SysError::ENOEXEC)?;
            let line = line.trim_matches([' ', '\t']);
            let (name, argument) = line.split_once([' ', '\t']).unwrap_or((line, ""));
            if name.is_empty() || (end == HEADER_BYTES && argument.is_empty()) {
                return Err(SysError::ENOEXEC);
            }
            (name, argument)
        } else if executable.ends_with(".sh") && !prefix.starts_with(b"\x7fELF")
            && !prefix.contains(&0) {
            // Keep AlphaOS's shell fallback for text scripts without an interpreter line.
            // The LoongArch BusyBox on the contest disk does not provide this fallback.
            ("/bin/sh", "")
        } else {
            let elf = xmas_elf::ElfFile::new(&reader).map_err(|_| SysError::ENOEXEC)?;
            task.exec(&elf, Some(file), argv_vec, envp_vec)?;
            return Ok(0);
        };
        if depth == MAX_INTERPRETERS {
            return Err(SysError::ELOOP);
        }
        let mut args = Vec::with_capacity(argv_vec.len() + 2);
        args.push(interpreter.to_string());
        let argument = argument.trim_start_matches([' ', '\t']);
        if !argument.is_empty() {
            args.push(argument.to_string());
        }
        args.push(executable);
        args.extend(argv_vec.into_iter().skip(1));
        executable = interpreter.to_string();
        argv_vec = args;
    }
    Err(SysError::ELOOP)
}

fn read_exec_vector(task: &TaskControlBlock, vector: usize, bytes_left: &mut usize) -> Result<Vec<String>, SysError> {
    const MAX_ARG_STRLEN: usize = 32 * PAGE_SIZE;
    let mut cursor = UserPtrRaw::new(vector as *const UserPtrRaw<u8>);
    let mut strings = Vec::new();
    if cursor.is_null() {
        return Ok(strings);
    }
    let mut vm = task.get_vm_space().lock();
    while !cursor.is_null() {
        let value = *cursor.ensure_read(&mut vm).ok_or(SysError::EFAULT)?.to_ref();
        if value.is_null() {
            break;
        }
        let overhead = 1 + core::mem::size_of::<usize>();
        let max_len = bytes_left.checked_sub(overhead).ok_or(SysError::E2BIG)?;
        let value = value.cstr_slice_with_limit(&mut vm, max_len.min(MAX_ARG_STRLEN - 1))
            .map_err(|err| if err == SysError::ENAMETOOLONG { SysError::E2BIG } else { err })?;
        let value = value.to_str().map_err(|_| SysError::EINVAL)?;
        *bytes_left -= value.len() + overhead;
        strings.push(value.to_string());
        cursor = cursor.add(1);
    }
    Ok(strings)
}


/// yield immediatly to another process
pub async fn sys_yield() -> SysResult {
    crate::utils::async_utils::yield_now().await;
    Ok(0)
}
/// change the size of the heap
pub fn sys_brk(addr: VirtAddr) -> SysResult {
    brk_from(current_task().unwrap(), addr)
}

pub(crate) fn brk_from(task: &Arc<crate::task::task::TaskControlBlock>, addr: VirtAddr) -> SysResult {
    let ret = task.with_mut_vm_space(|vm_space| vm_space.reset_heap_break(addr).0) as isize;
    #[cfg(not(feature = "smp"))]
    if addr.0 != 0 && addr.0 == ret as usize {
        task.get_trap_cx().repeat.kind = hal::trap::Repeat::HEAP_GROW;
    }
    // info!("[sys_brk] addr: {:#x}, ret: {:#x}", addr.0, ret);
    Ok(ret)
}

/// syscall: get_ppid
pub fn sys_getppid() -> SysResult {
    let task = current_task().unwrap();
    if let Some(parent) = task.parent_task() {
        return Ok(parent.pid() as isize);
    } else {
        return Ok(INITPROC.pid() as isize);
    }
}
/// get the process group id of the specified process
pub fn sys_getpgid(pid: usize) -> SysResult {
    log::debug!("[sys_getpgid]: caller pgid: {}, target pid: {}", current_task().unwrap().pgid(), pid);
    if pid == 0 {
        Ok(current_task().unwrap().pgid() as isize)
    }else {
        match TASK_MANAGER.get_task(pid){
            Some(task) => {
                Ok(task.pgid() as isize)
            }
            None => {
                Err(SysError::ESRCH)
            }
        }
    }
}
/// set the process group id of the specified process
pub fn sys_setpgid(pid: usize, pgid: usize) -> SysResult {
    let task = if pid == 0 {
        current_task().unwrap().clone()
    } else {
        TASK_MANAGER.get_task(pid).ok_or(SysError::ESRCH)?
    };

    if pgid == 0 {
        PROCESS_GROUP_MANAGER.add_group(&task);
    }else {
        if PROCESS_GROUP_MANAGER.has_group(pgid) {
            PROCESS_GROUP_MANAGER.add_task_to_group(pgid, &task);
        }else {
            PROCESS_GROUP_MANAGER.add_group(&task);
        }
    }
    Ok(0)
}
/// exit_group - exit all threads in a process
pub fn sys_exit_group(exit_code: i32) -> SysResult {
    let task = current_task().unwrap();
    // log::info!("[sys_exit_group] task group {} exited with exit code {}", task.pid(), exit_code);
    task.do_group_exit((exit_code as usize & 0xFF) << 8);
    Ok(0)
}

/// syscall: getuid
/// returns the real user ID of the calling process.
/// These functions are always successful and never modify errno.
/// todo
pub fn sys_getuid() -> SysResult {
    let task = current_task().unwrap();
    Ok(task.ruid() as isize)
}

/// syscall: geteuid
/// returns the effective user ID of the calling process.
/// todo
pub fn sys_geteuid() -> SysResult {
    let task = current_task().unwrap();
    Ok(task.euid() as isize)
}

pub fn sys_getgid() -> SysResult {
    let task = current_task().unwrap();
    Ok(task.rgid() as isize)
}

/// syscall: getegid
/// getegid() returns the effective group ID of the calling process.
/// todo
pub fn sys_getegid() -> SysResult {
    let task = current_task().unwrap();
    Ok(task.egid() as isize)
}

///
pub fn sys_setsid() -> SysResult {
    let task = current_task().unwrap();
    Ok(task.pid() as isize)
}
///  long syscall(SYS_clone3, struct clone_args *cl_args, size_t size);
///  glibc provides no wrapper for clone3(), necessitating the
/// use of syscall(2).
pub async fn sys_clone3(cl_args_ptr: usize, size: usize) -> SysResult {
    let task = current_task().unwrap();
    // log::info!("[sys_clone3]: cl_args_ptr: {:x}, size: {}" , cl_args_ptr, size);

    if size > PAGE_SIZE {
        return Err(SysError::E2BIG);
    }
    if size < CLONE_ARGS_SIZE_VER0 {
        return Err(SysError::EINVAL);
    }
    // let cl_args = unsafe {
    //     Instruction::set_sum();
    //     *(cl_args_ptr as *const CloneArgs)
    // };
    let cl_args = *UserPtrRaw::new(cl_args_ptr as *const CloneArgs)
    .ensure_read(&mut task.get_vm_space().lock())
    .ok_or(SysError::EFAULT)?
    .to_ref();
    let flags = cl_args.flags;
    // log::info!("[sys_clone3]: flags: {:x}", flags);
    let stack = VirtAddr::from(cl_args.stack);
    // log::info!("[sys_clone3]: stack: {:x}", stack.0);
    let parent_tid = VirtAddr(cl_args.parent_tid);
    // log::info!("[sys_clone3]: parent_tid: {:x}", parent_tid.0);
    let tls = VirtAddr::from(cl_args.tls);
    // log::info!("[sys_clone3]: tls: {:x}", tls.0);
    let child_tid = VirtAddr(cl_args.child_tid);
    // log::info!("[sys_clone3]: child_tid: {:x}", child_tid.0);
    // log::info!("[sys_clone3]: stack_size: {}, set_tid_size: {}, cgroup: {}" , cl_args.stack_size, cl_args.set_tid_size, cl_args.cgroup);
    #[cfg(target_arch="riscv64")]
    {
        sys_clone(flags, stack + cl_args.stack_size, parent_tid, tls, child_tid).await
    } 
    #[cfg(target_arch="loongarch64")] 
    {
        sys_clone(flags, stack + cl_args.stack_size, parent_tid, child_tid, tls).await
    }
}

//  * @flags:        Flags for the new process.
//  *                All flags are valid except for CSIGNAL and
//  *                CLONE_DETACHED.
//  * @pidfd:        If CLONE_PIDFD is set, a pidfd will be
//  *                returned in this argument.
//  * @child_tid:    If CLONE_CHILD_SETTID is set, the TID of the
//  *                child process will be returned in the child's
//  *                memory.
//  * @parent_tid:   If CLONE_PARENT_SETTID is set, the TID of
//  *                the child process will be returned in the
//  *                parent's memory.
//  * @exit_signal:  The exit_signal the parent process will be
//  *                sent when the child exits.
//  * @stack:        Specify the location of the stack for the
//  *                child process.
//  *                Note, @stack is expected to point to the
//  *                lowest address. The stack direction will be
//  *                determined by the kernel and set up
//  *                appropriately based on @stack_size.
//  * @stack_size:   The size of the stack for the child process.
//  * @tls:          If CLONE_SETTLS is set, the tls descriptor
//  *                is set to tls.
//  * @set_tid:      Pointer to an array of type *pid_t. The size
//  *                of the array is defined using @set_tid_size.
//  *                This array is used to select PIDs/TIDs for
//  *                newly created processes. The first element in
//  *                this defines the PID in the most nested PID
//  *                namespace. Each additional element in the array
//  *                defines the PID in the parent PID namespace of
//  *                the original PID namespace. If the array has
//  *                less entries than the number of currently
//  *                nested PID namespaces only the PIDs in the
//  *                corresponding namespaces are set.
//  * @set_tid_size: This defines the size of the array referenced
//  *                in @set_tid. This cannot be larger than the
//  *                kernel's limit of nested PID namespaces.
//  * @cgroup:       If CLONE_INTO_CGROUP is specified set this to
//  *                a file descriptor for the cgroup.
/// clone_args structure for clone3()
/// * struct clone_args - arguments for the clone3 syscall
#[derive(Debug, Copy, Clone)]
#[repr(C)]
struct CloneArgs {
    pub flags: u64,
    pub pidfd: usize,
    pub child_tid: usize,
    pub parent_tid: usize,
    pub exit_signal: i32,
    pub _pad: i32,
    pub stack: usize,
    pub stack_size: usize,
    pub tls: usize,
    pub set_tid: usize,
    pub set_tid_size: usize,
    pub cgroup: i32,
    pub idle: i32,
    pub func: usize,
    pub func_arg: usize,
}

const  CLONE_ARGS_SIZE_VER0: usize = 64;
const _CLONE_ARGS_SIZE_VER1:usize =  80; /* sizeof second published struct */
const _CLONE_ARGS_SIZE_VER2: usize =  88; /* sizeof third published struct */
