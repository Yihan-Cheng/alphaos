// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Dependency: lwext4_rust via PACTHEMAN123/ext4fs @ 6de4d23 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: lullabyeoytl/smoltcp_chronix @ 5ac01e1 (see Cargo.lock and THIRD_PARTY.md).
// Dependency: virtio-drivers 0.9.0 (see Cargo.lock and THIRD_PARTY.md).
//! io related syscall

use core::{cmp, future::Future, mem, num::NonZeroI64, pin::Pin, ptr::read, sync::atomic::AtomicUsize, task::{Context, Poll}, time::Duration, usize};
use alloc::{boxed::Box, string::ToString};
use alloc::{collections::btree_map::BTreeMap, sync::Arc, vec::Vec};
use async_trait::async_trait;
use hal::instruction::{Instruction, InstructionHal};
use log::SetLoggerError;
use lwext4_rust::bindings::PRIX16;
use smoltcp::time;
use spin::{Lazy, Mutex};
use universal_hash::generic_array::functional;
use virtio_drivers::device::socket::SocketError;
use xmas_elf::reader;

use crate::{fs::{vfs::{file::PollEvents, File, FileInner}, OpenFlags}, mm::{UserPtrRaw, UserSliceRaw}, signal::{msg_queue::{MessageQueue, MqAttr, MqError, NotifyRegistration, Sigevent, MQ_FLAG_NONBLOCK, SIGEV_NONE, SIGEV_SIGNAL}, SigSet, SIGKILL}, sync::mutex::SpinNoIrqLock, task::{current_task, fs::{FdFlags, FdInfo}, signal::IntrBySignalFuture}, timer::{ffi::TimeSpec, get_current_time_duration, timed_task::{TimedTaskFuture, TimedTaskOutput}}, utils::{suspend_now, user_path_to_string, Select2Futures, SelectOutput}};
use crate::fs::tmpfs::dentry::TmpDentry;
use super::{SysError, SysResult};

#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[allow(missing_docs)]
pub struct PollFd {
    /// file descriptor
    fd: i32,
    /// requested events    
    events: PollEvents,
    /// returned events
    revents: PollEvents,
}
/// Keep the original slot number even when the caller includes negative or invalid fds.
struct PPollFuture {
    polls: Vec<(usize, PollEvents, Arc<dyn File>)>,
    invalid: bool,
}

impl Future for PPollFuture {
    type Output = Vec<(usize, PollEvents)>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut ready = Vec::new();
        for (index, requested, file) in &self.polls {
            let events = *requested | PollEvents::HUP | PollEvents::ERR;
            let mut poll = core::pin::pin!(file.poll(events));
            if let Poll::Ready(result) = poll.as_mut().poll(cx) {
                let result = result & events;
                if !result.is_empty() {
                    ready.push((*index, result));
                }
            }
        }
        if self.invalid || !ready.is_empty() { Poll::Ready(ready) } else { Poll::Pending }
    }
}

fn poll_timeout(ptr: usize) -> Result<Option<TimeSpec>, SysError> {
    if ptr == 0 { return Ok(None); }
    let task = current_task().unwrap();
    let spec = *UserPtrRaw::new(ptr as *const TimeSpec)
        .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?.to_ref();
    if !spec.is_valid() { return Err(SysError::EINVAL); }
    Ok(Some(spec))
}

fn poll_mask(ptr: usize, size: usize) -> Result<Option<SigSet>, SysError> {
    if ptr == 0 { return Ok(None); }
    if size != size_of::<SigSet>() { return Err(SysError::EINVAL); }
    let task = current_task().unwrap();
    let mask = *UserPtrRaw::new(ptr as *const SigSet)
        .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?.to_ref();
    Ok(Some(mask - (SigSet::SIGKILL | SigSet::SIGSTOP)))
}

async fn wait_for_fds<F>(poll: F, timeout: Option<TimeSpec>, mask: Option<SigSet>)
    -> Result<Vec<(usize, PollEvents)>, SysError>
where
    F: Future<Output = Vec<(usize, PollEvents)>> + Send + 'static,
{
    let task = current_task().unwrap();
    let old_mask = mask.map(|mask| task.with_mut_sig_manager(|m| {
        core::mem::replace(&mut m.blocked_sigs, mask)
    }));
    let blocked = task.with_sig_manager(|m| m.blocked_sigs);
    task.set_interruptable();
    task.set_wake_up_sigs(!blocked);
    let interrupted = IntrBySignalFuture { task: task.clone(), mask: blocked };
    let ready = if let Some(spec) = timeout {
        match Select2Futures::new(TimedTaskFuture::new(spec.into(), poll), interrupted).await {
            SelectOutput::Output1(TimedTaskOutput::OK(ready)) => Ok(ready),
            SelectOutput::Output1(TimedTaskOutput::TimedOut) => Ok(Vec::new()),
            SelectOutput::Output2(_) => Err(SysError::EINTR),
        }
    } else {
        match Select2Futures::new(poll, interrupted).await {
            SelectOutput::Output1(ready) => Ok(ready),
            SelectOutput::Output2(_) => Err(SysError::EINTR),
        }
    };
    task.set_running();
    if let Some(mask) = old_mask {
        task.with_mut_sig_manager(|m| {
            m.blocked_sigs = mask;
            m.wake_sigs = !mask;
        });
    }
    ready
}

// A small, ready poll needs no heap-backed wait set. Resolve the full
// snapshot before copyout. Unsupported drivers, real mask changes and
// waits use sys_ppoll, which owns all references across suspension.
#[cfg(not(feature = "smp"))]
#[inline(never)]
pub(crate) fn try_poll_ready(fds: usize, n: usize, timeout: usize, mask: usize)
    -> Option<SysResult>
{
    const LIMIT: usize = 8;
    if mask != 0 || n == 0 || n > LIMIT || fds % align_of::<PollFd>() != 0 {
        return None;
    }
    let task = current_task()?;
    let now = match poll_timeout(timeout) {
        Ok(t) => t.is_some_and(|s| s.is_zero()),
        Err(e) => return Some(Err(e)),
    };
    // Check before forming a reference. The table may abut a guard page.
    let mut local = [PollFd { fd: -1, events: PollEvents::empty(), revents: PollEvents::empty() }; LIMIT];
    let slots = &mut local[..n];
    {
        let mut vm = task.get_vm_space().lock();
        let ptr = UserSliceRaw::new(fds as *const PollFd, n);
        let Some(src) = ptr.ensure_read(&mut vm) else { return Some(Err(SysError::EFAULT)); };
        slots.copy_from_slice(src.to_ref());
    }
    let w = task.waker_ref().as_ref()?;
    let ready = task.with_fd_table(|table| {
        let mut count = 0;
        for slot in slots.iter_mut() {
            slot.revents = if slot.fd < 0 {
                PollEvents::empty()
            } else if let Ok(file) = table.get_file_ref(slot.fd as usize) {
                let events = slot.events | PollEvents::HUP | PollEvents::ERR;
                if file.uses_default_poll() {
                    events & (PollEvents::IN | PollEvents::OUT)
                } else {
                    file.poll_probe(w, events)? & events
                }
            } else {
                PollEvents::INVAL
            };
            count += (!slot.revents.is_empty()) as isize;
        }
        Some(count)
    })?;
    if ready == 0 && !now { return None; }
    let mut vm = task.get_vm_space().lock();
    let Some(dst) = UserSliceRaw::new(fds as *mut PollFd, n).ensure_write(&mut vm)
        else { return Some(Err(SysError::EFAULT)); };
    for (out, slot) in dst.to_mut().iter_mut().zip(slots) {
        out.revents = slot.revents;
    }
    Some(Ok(ready))
}

/// Wait for the requested poll events and copy results back to their original slots.
pub async fn sys_ppoll(fds: usize, nfds: usize, timeout_ts: usize, sigmask: usize, sigset_size: usize) -> SysResult {
    if nfds > crate::task::fs::MAX_FDS { return Err(SysError::EINVAL); }
    let task = current_task().unwrap();
    let timeout = poll_timeout(timeout_ts)?;
    let mask = poll_mask(sigmask, sigset_size)?;
    let mut slots = Vec::new();
    if nfds != 0 {
        let input = UserSliceRaw::new(fds as *const PollFd, nfds)
            .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        slots.extend_from_slice(input.to_ref());
    }
    let mut polls = Vec::with_capacity(nfds);
    let mut count = 0;
    task.with_fd_table(|table| {
        for (index, slot) in slots.iter_mut().enumerate() {
            slot.revents = PollEvents::empty();
            if slot.fd < 0 { continue; }
            match table.get_file(slot.fd as usize) {
                Ok(file) => polls.push((index, slot.events, file)),
                Err(_) => { slot.revents = PollEvents::INVAL; count += 1; }
            }
        }
    });
    let ready = wait_for_fds(PPollFuture { polls, invalid: count != 0 }, timeout, mask).await?;
    count += ready.len();
    for (index, events) in ready { slots[index].revents = events; }
    if nfds != 0 {
        let dst = UserSliceRaw::new(fds as *mut PollFd, nfds)
            .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
        dst.to_mut().copy_from_slice(&slots);
    }
    Ok(count as isize)
}

// Common one-set select. Use an aligned snapshot, so a COW write fault
// cannot change the fd list that was just checked. No output on a miss.
#[inline(never)]
fn select_regular(
    nfds: usize, ptr: usize, timeout: usize, mask: usize,
) -> Option<SysResult> {
    let task = current_task().unwrap();
    let mut vm = task.get_vm_space().lock();
    if mask != 0 {
        let desc = UserPtrRaw::new(mask as *const [usize; 2]).ensure_read(&mut vm)?;
        if desc.to_ref()[0] != 0 { return None; }
    }
    let n = nfds.div_ceil(64);
    let src = UserSliceRaw::new(ptr as *const u64, n).ensure_read(&mut vm)?;
    let mut words = [0u64; 4];
    words[..n].copy_from_slice(src.to_ref());
    words[n - 1] &= u64::MAX >> ((n * 64) - nfds);
    let immediate = if timeout != 0 {
        let spec = *UserPtrRaw::new(timeout as *const TimeSpec).ensure_read(&mut vm)?.to_ref();
        if !spec.is_valid() { return Some(Err(SysError::EINVAL)); }
        spec.tv_sec == 0 && spec.tv_nsec == 0
    } else { false };
    drop(vm);
    let ready = task.with_fd_table(|table| {
        let mut ready = 0;
        for (index, &bits) in words[..n].iter().enumerate() {
            if bits & !table.default_poll_word(index) != 0 { return None; }
            ready += bits.count_ones() as isize;
        }
        Some(ready)
    })?;
    if ready == 0 && !immediate { return None; }
    let mut vm = task.get_vm_space().lock();
    let Some(out) = UserSliceRaw::new(ptr as *mut u64, n).ensure_write(&mut vm)
        else { return Some(Err(SysError::EFAULT)); };
    out.to_mut().copy_from_slice(&words[..n]);
    // No signal mask change, no sleep and no copying between sets. A
    // repeated request must still read all inputs. Never arm after a COW
    // fault until the final private, readable/writable span is verified.
    #[cfg(not(feature = "smp"))]
    if ready > 0 && immediate && timeout != 0 {
        let set = vm.repeat_word(ptr, n * 8, true);
        let time = vm.repeat_word(timeout, 16, false);
        let desc = if mask == 0 { Some(0) } else { vm.repeat_word(mask, 16, false) };
        if let (Some(set), Some(time), Some(desc), Some(read)) =
            (set, time, desc, vm.repeat_word(ptr, n * 8, false))
        {
            if set == read {
                let hint = &mut task.get_trap_cx().repeat;
                hint.fd_or_signo = nfds;
                hint.address = set;
                hint.extra = time;
                hint.data[..4].copy_from_slice(&words.map(|x| x as usize));
                hint.data[4] = desc;
                // Ignore bits above nfds on input, but clear them on
                // output just like the ordinary copy of the masked set.
                hint.data[5] = n - 1;
                hint.data[6] = (u64::MAX >> (n * 64 - nfds)) as usize;
                hint.data[7] = set + (n - 1) * 8;
                hint.data[8] = words[n - 1] as usize;
                hint.kind = hal::trap::Repeat::READY_SET;
            }
        }
    }
    Some(Ok(ready))
}

// Snapshot both fd sets before any result is written. One-word select
// covers small socket and pipe sets without allocating or clearing full
// fd_set arrays. A non-null signal mask or a non-ready blocking set
// still needs the interruptible wait in sys_pselect6.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn select_word(nfds: usize, rd: usize, wr: usize, timeout: usize, mask: usize)
    -> Option<SysResult>
{
    use crate::config::PAGE_SIZE;
    let task = current_task().unwrap();
    let _sum = crate::processor::context::SumGuard::new();
    let mut vm = task.get_vm_space().lock();
    if mask != 0 {
        let desc = UserPtrRaw::new(mask as *const [usize; 2]).ensure_read(&mut vm)?;
        if desc.to_ref()[0] != 0 { return None; }
    }
    let valid = u64::MAX >> (64 - nfds);
    // Each non-null set is a single aligned word. Compare original VAs,
    // not canonicalized page numbers. Each phase checks its own permission
    // under the VM lock, including after a fork or a read-only mapping.
    let same_page = rd != 0 && rd / PAGE_SIZE == wr / PAGE_SIZE;
    let read = if rd != 0 {
        vm.ensure_read_page(rd).ok()?;
        // SAFETY: aligned word wholly inside the verified page.
        unsafe { (rd as *const u64).read() & valid }
    } else { 0 };
    let write = if wr != 0 {
        if !same_page { vm.ensure_read_page(wr).ok()?; }
        // SAFETY: either the read set proved this page or we did so here.
        unsafe { (wr as *const u64).read() & valid }
    } else { 0 };
    let immediate = if timeout == 0 { false } else {
        let spec = UserPtrRaw::new(timeout as *const TimeSpec).ensure_read(&mut vm)?;
        let spec = spec.to_ref();
        if !spec.is_valid() { return Some(Err(SysError::EINVAL)); }
        spec.tv_sec == 0 && spec.tv_nsec == 0
    };
    drop(vm);
    let waker = task.waker_ref().as_ref()?;
    let (r, w, count) = match task.with_fd_table(|table| {
        let defaults = table.default_poll_word(0);
        let (mut r, mut w) = (defaults & read, defaults & write);
        let mut scan = (read | write) & !defaults;
        while scan != 0 {
            let bit = scan & scan.wrapping_neg();
            let fd = bit.trailing_zeros() as usize;
            scan &= scan - 1;
            let Ok(file) = table.get_file_ref(fd) else { return Some(Err(SysError::EBADF)); };
            if file.uses_default_poll() {
                r |= read & bit;
                w |= write & bit;
                continue;
            }
            let mut events = PollEvents::empty();
            if bit & read != 0 { events.insert(PollEvents::IN); }
            if bit & write != 0 { events.insert(PollEvents::OUT); }
            let ready = file.poll_probe(waker, events)?;
            if ready.intersects(PollEvents::IN | PollEvents::HUP | PollEvents::ERR) { r |= read & bit; }
            if ready.intersects(PollEvents::OUT | PollEvents::ERR) { w |= write & bit; }
        }
        // Single descriptor probes count at most one result per set.
        // Avoid software popcount on machines without a bit-count ISA.
        let active = r | w;
        let count = if active & active.wrapping_sub(1) == 0 {
            (r != 0) as isize + (w != 0) as isize
        } else {
            (r.count_ones() + w.count_ones()) as isize
        };
        Some(Ok((r, w, count)))
    })? {
        Ok(sets) => sets,
        Err(e) => return Some(Err(e)),
    };
    if count == 0 && !immediate { return None; }
    let mut vm = task.get_vm_space().lock();
    if rd != 0 {
        if vm.ensure_write_page(rd).is_err() { return Some(Err(SysError::EFAULT)); }
        // SAFETY: the VM guard pins the aligned word after resolving COW.
        unsafe { (rd as *mut u64).write(r); }
    }
    if wr != 0 {
        if !same_page && vm.ensure_write_page(wr).is_err() {
            return Some(Err(SysError::EFAULT));
        }
        // SAFETY: both inputs were copied before the first store. This
        // page was validated for writing above, even if the sets alias.
        unsafe { (wr as *mut u64).write(w); }
    }
    Some(Ok(count))
}

/// Return immediately if every bit can be resolved synchronously.
pub fn try_sync_pselect6(
    nfds: i32,
    readfds_ptr: usize,
    writefds_ptr: usize,
    exceptfds_ptr: usize,
    timeout_ptr: usize,
    sigmask_ptr: usize,
) -> Option<SysResult> {
    const MAX_FDS: usize = crate::task::fs::MAX_FDS;
    if nfds == 0 {
        return None;
    }
    if nfds < 0 || nfds as usize > MAX_FDS {
        return Some(Err(SysError::EINVAL));
    }
    let nfds = nfds as usize;
    #[cfg(not(feature = "smp"))]
    if nfds <= 64 && exceptfds_ptr == 0
        && (readfds_ptr | writefds_ptr | timeout_ptr | sigmask_ptr) & 7 == 0
    {
        return select_word(nfds, readfds_ptr, writefds_ptr, timeout_ptr, sigmask_ptr);
    }
    #[cfg(not(feature = "smp"))]
    if nfds <= 256 && exceptfds_ptr == 0 && ((readfds_ptr == 0) != (writefds_ptr == 0))
        && (readfds_ptr | writefds_ptr | timeout_ptr | sigmask_ptr) & 7 == 0
    {
        if let Some(res) = select_regular(nfds, readfds_ptr | writefds_ptr, timeout_ptr, sigmask_ptr) {
            return Some(res);
        }
    }
    select_many(nfds, readfds_ptr, writefds_ptr, exceptfds_ptr, timeout_ptr, sigmask_ptr)
}

// Keep the full array snapshots and scan's stack frame out of small probes.
#[inline(never)]
fn select_many(nfds: usize, readfds_ptr: usize, writefds_ptr: usize,
    exceptfds_ptr: usize, timeout_ptr: usize, sigmask_ptr: usize) -> Option<SysResult>
{
    const SET_CAP: usize = crate::task::fs::MAX_FDS.div_ceil(8);
    let task = current_task().unwrap();
    let bytes = nfds.div_ceil(usize::BITS as usize) * size_of::<usize>();
    let pointers = [readfds_ptr, writefds_ptr, exceptfds_ptr];
    let mut sets = [[0u8; SET_CAP]; 3];
    let timeout;
    {
        let mut vm = task.get_vm_space().lock();
        // Some libc wrappers pass {NULL, sizeof(sigset_t)} for select.
        // Only real mask changes require the asynchronous signal protocol.
        if sigmask_ptr != 0 {
            let desc = UserPtrRaw::new(sigmask_ptr as *const [usize; 2]).ensure_read(&mut vm)?;
            if desc.to_ref()[0] != 0 { return None; }
        }
        for (set, ptr) in sets.iter_mut().zip(pointers) {
            if ptr != 0 && bytes != 0 {
                let Some(input) = UserSliceRaw::new(ptr as *const u8, bytes).ensure_read(&mut vm) else {
                    return Some(Err(SysError::EFAULT));
                };
                set[..bytes].copy_from_slice(input.to_ref());
            }
        }
        timeout = if timeout_ptr == 0 {
            None
        } else {
            let Some(spec_ref) = UserPtrRaw::new(timeout_ptr as *const TimeSpec).ensure_read(&mut vm) else {
                return Some(Err(SysError::EFAULT));
            };
            let spec = *spec_ref.to_ref();
            if !spec.is_valid() {
                return Some(Err(SysError::EINVAL));
            }
            Some(spec)
        };
    }

    let [s0, s1, s2] = &sets;
    let mut output = [[0u8; SET_CAP]; 3];
    let [o0, o1, o2] = &mut output;

    let mut count = 0isize;
    let mut waker_guard = None;
    let scan = task.with_fd_table(|table| {
        // A word of regular files can be completed as a unit. Fall back
        // before touching outputs if any bit needs per-file validation.
        if exceptfds_ptr == 0 && (readfds_ptr == 0 || writefds_ptr == 0) {
            let (src, dst) = if readfds_ptr != 0 { (s0, &mut *o0) } else { (s1, &mut *o1) };
            let mut all_default = true;
            for (i, chunk) in src[..bytes].chunks_exact(8).enumerate() {
                let valid = u64::MAX >> (64 - (nfds - i * 64).min(64));
                let bits = u64::from_le_bytes(chunk.try_into().unwrap()) & valid;
                if bits & !table.default_poll_word(i) != 0 {
                    all_default = false;
                    break;
                }
            }
            if all_default {
                for (i, chunk) in src[..bytes].chunks_exact(8).enumerate() {
                    let valid = u64::MAX >> (64 - (nfds - i * 64).min(64));
                    let bits = u64::from_le_bytes(chunk.try_into().unwrap()) & valid;
                    count += bits.count_ones() as isize;
                    dst[i*8..i*8+8].copy_from_slice(&bits.to_le_bytes());
                }
                return Ok(());
            }
        }
        let active_bytes = nfds.div_ceil(8);
        for byte in 0..active_bytes {
            let mut bits = s0[byte] | s1[byte] | s2[byte];
            if bits == 0 {
                continue;
            }
            let valid = 0xffu8 >> (8 - (nfds - byte * 8).min(8));
            let mut defaults = table.default_poll_byte(byte) & valid;
            bits &= !defaults;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let fd = byte * 8 + bit;
                if fd >= nfds {
                    break;
                }
                bits &= bits - 1;
                let Some(entry) = table.fd_table.get(fd).and_then(Option::as_ref) else {
                    return Err(Some(SysError::EBADF));
                };
                if entry.file.uses_default_poll() {
                    defaults |= 1 << bit;
                } else {
                    if waker_guard.is_none() {
                        waker_guard = Some(task.waker_ref());
                    }
                    let Some(w) = waker_guard.as_ref().and_then(|g| g.as_ref()) else {
                        return Err(None);
                    };
                    let mask = 1u8 << bit;
                    let mut requested = PollEvents::empty();
                    if s0[byte] & mask != 0 { requested.insert(PollEvents::IN); }
                    if s1[byte] & mask != 0 { requested.insert(PollEvents::OUT); }
                    if s2[byte] & mask != 0 { requested.insert(PollEvents::PRI); }
                    let Some(result) = entry.file.poll_probe(w, requested) else {
                        return Err(None);
                    };
                    let mut ready = result & requested;
                    if result.intersects(PollEvents::HUP | PollEvents::ERR) {
                        ready |= requested & PollEvents::IN;
                    }
                    if result.contains(PollEvents::ERR) {
                        ready |= requested & PollEvents::OUT;
                    }
                    if ready.contains(PollEvents::IN) { o0[byte] |= mask; count += 1; }
                    if ready.contains(PollEvents::OUT) { o1[byte] |= mask; count += 1; }
                    if ready.contains(PollEvents::PRI) { o2[byte] |= mask; count += 1; }
                }
            }
            if defaults != 0 {
                let sel0 = s0[byte] & defaults;
                let sel1 = s1[byte] & defaults;
                o0[byte] |= sel0;
                o1[byte] |= sel1;
                count += (sel0.count_ones() + sel1.count_ones()) as isize;
            }
        }
        Ok(())
    });
    match scan {
        Ok(()) => {}
        Err(Some(err)) => return Some(Err(err)),
        Err(None) => return None,
    }
    let zero_timeout = timeout.is_some_and(|t| t.tv_sec == 0 && t.tv_nsec == 0);
    if count == 0 && !zero_timeout {
        return None;
    }
    if bytes != 0 {
        let outs = [&*o0, &*o1, &*o2];
        let mut vm = task.get_vm_space().lock();
        for (out_slice, ptr) in outs.into_iter().zip(pointers) {
            if ptr != 0 {
                let Some(dst) = UserSliceRaw::new(ptr as *mut u8, bytes).ensure_write(&mut vm) else {
                    return Some(Err(SysError::EFAULT));
                };
                dst.to_mut().copy_from_slice(&out_slice[..bytes]);
            }
        }
    }
    Some(Ok(count))
}

/// Monitor the requested descriptor bits, temporarily replacing the signal mask.
#[inline(never)]
pub async fn sys_pselect6(
    nfds: i32,
    readfds_ptr: usize,
    writefds_ptr: usize,
    exceptfds_ptr: usize,
    timeout_ptr: usize,
    sigmask_ptr: usize,
) -> SysResult {
    const MAX_FDS: usize = crate::task::fs::MAX_FDS;
    if nfds < 0 || nfds as usize > MAX_FDS {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap();
    let nfds = nfds as usize;
    if nfds == 0 && sigmask_ptr == 0 && timeout_ptr != 0 {
        let spec = poll_timeout(timeout_ptr)?.ok_or(SysError::EINVAL)?;
        if spec.tv_sec == 0 && spec.tv_nsec <= 100_000 {
            if spec.tv_nsec == 0 {
                return Ok(0);
            }
            // A sub-tick sleep can expire before its first timer poll.
            // Give peers a turn, then honor the original deadline and signals.
            let duration: core::time::Duration = spec.into();
            let deadline = get_current_time_duration() + duration;
            if crate::executor::has_runnable_task() {
                crate::utils::yield_now().await;
            }
            if task.with_sig_manager(|m| m.check_pending_flag(!(m.blocked_sigs | m.ignored_sets())))
                || !crate::timer::timed_task::suspend_clock_sleep(task, deadline).await.is_zero()
            {
                return Err(SysError::EINTR);
            }
            return Ok(0);
        }
    }
    let bytes = nfds.div_ceil(usize::BITS as usize) * size_of::<usize>();
    let pointers = [readfds_ptr, writefds_ptr, exceptfds_ptr];
    let events = [PollEvents::IN, PollEvents::OUT, PollEvents::PRI];
    let mut sets = [[0u8; MAX_FDS.div_ceil(8)]; 3];
    for (set, ptr) in sets.iter_mut().zip(pointers) {
        if ptr != 0 && bytes != 0 {
            let input = UserSliceRaw::new(ptr as *const u8, bytes)
                .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
            set[..bytes].copy_from_slice(input.to_ref());
        }
    }
    let mut polls = Vec::new();
    let mut output = [[0u8; MAX_FDS.div_ceil(8)]; 3];
    let mut count = 0;
    task.with_fd_table(|table| {
        for byte in 0..nfds.div_ceil(8) {
            let mut bits = sets[0][byte] | sets[1][byte] | sets[2][byte];
            let valid = 0xffu8 >> (8 - (nfds - byte * 8).min(8));
            let mut defaults = table.default_poll_byte(byte) & valid;
            bits &= !defaults;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                let fd = byte * 8 + bit;
                if fd >= nfds {
                    break;
                }
                bits &= bits - 1;
                let entry = table.fd_table.get(fd).and_then(Option::as_ref)
                    .ok_or(SysError::EBADF)?;
                // Default polling reports read/write synchronously. Snapshot
                // these bits under the descriptor lock and retain only dynamic files.
                if entry.file.uses_default_poll() {
                    defaults |= 1 << bit;
                } else {
                    let mut requested = PollEvents::empty();
                    for (set, event) in sets.iter().zip(events) {
                        if set[byte] & (1 << bit) != 0 {
                            requested.insert(event);
                        }
                    }
                    polls.push((fd, requested, entry.file.clone()));
                }
            }
            for index in 0..2 {
                let selected = sets[index][byte] & defaults;
                output[index][byte] = selected;
                count += selected.count_ones() as isize;
            }
        }
        Ok::<_, SysError>(())
    })?;
    let timeout = poll_timeout(timeout_ptr)?;
    let mask = if sigmask_ptr == 0 {
        None
    } else {
        let [address, size] = *UserPtrRaw::new(sigmask_ptr as *const [usize; 2])
            .ensure_read(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?.to_ref();
        poll_mask(address, size)?
    };
    let ready = if count != 0 && polls.is_empty() && mask.is_none() {
        Vec::new()
    } else {
        wait_for_fds(PSelectFuture { polls, already_ready: count != 0 }, timeout, mask).await?
    };
    for (fd, ready_events) in ready {
        for (set, event) in output.iter_mut().zip(events) {
            if ready_events.contains(event) {
                set[fd / 8] |= 1 << (fd % 8);
                count += 1;
            }
        }
    }
    for (set, ptr) in output.iter().zip(pointers) {
        if ptr != 0 && bytes != 0 {
            let dst = UserSliceRaw::new(ptr as *mut u8, bytes)
                .ensure_write(&mut task.get_vm_space().lock()).ok_or(SysError::EFAULT)?;
            dst.to_mut().copy_from_slice(&set[..bytes]);
        }
    }
    Ok(count)
}

/// select future for aysnc select system call
pub struct PSelectFuture {
    already_ready: bool,
    polls: Vec<(usize, PollEvents, Arc<dyn File>)>,
}

impl Future for PSelectFuture {
    type Output = Vec<(usize, PollEvents)>;

    /// Return vec of futures that are ready. Return `Poll::Pending` if
    /// no futures are ready.
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut ret_vec = Vec::new();
        for (fd, requested, file) in &self.polls {
            let mut poll = core::pin::pin!(file.poll(*requested));
            if let Poll::Ready(result) = poll.as_mut().poll(cx) {
                let mut ready = result & *requested;
                if result.intersects(PollEvents::HUP | PollEvents::ERR) {
                    ready |= *requested & PollEvents::IN;
                }
                if result.contains(PollEvents::ERR) {
                    ready |= *requested & PollEvents::OUT;
                }
                if !ready.is_empty() {
                    ret_vec.push((*fd, ready));
                }
            }
        }
        if self.already_ready || !ret_vec.is_empty() {
            Poll::Ready(ret_vec)
        } else {
            Poll::Pending
        }
    }
}


bitflags! {
    // define in <uapi/linux/eventpoll.h>
    pub struct EPollEvents: u32 {
        const EPOLLIN	    = 0x00000001;
        const EPOLLPRI	    = 0x00000002;
        const EPOLLOUT	    = 0x00000004;
        const EPOLLERR	    = 0x00000008;
        const EPOLLHUP	    = 0x00000010;
        const EPOLLNVAL	    = 0x00000020;
        const EPOLLRDNORM	= 0x00000040;
        const EPOLLRDBAND	= 0x00000080;
        const EPOLLWRNORM	= 0x00000100;
        const EPOLLWRBAND	= 0x00000200;
        const EPOLLMSG	    = 0x00000400;
        const EPOLLRDHUP	= 0x00002000;
        // input flags
        const EPOLL_URING_WAKE  = 0x08000000;
        const EPOLLEXCLUSIVE    = 0x10000000;
        const EPOLLWAKEUP       = 0x20000000;
        const EPOLLONESHOT      = 0x40000000;
        const EPOLLET           = 0x80000000;
    }
}

impl EPollEvents {
    // remove the input flags
    pub fn remove_input(&mut self) -> Self {
        let mut ret = *self;
        ret.remove(
            EPollEvents::EPOLL_URING_WAKE |
            EPollEvents::EPOLLEXCLUSIVE |
            EPollEvents::EPOLLWAKEUP |
            EPollEvents::EPOLLONESHOT |
            EPollEvents::EPOLLET
        );
        ret
    }
}

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct EPollEvent {
    events: EPollEvents,
    data: usize,
}

pub struct EPollFd {
    file:  Arc<dyn File>,
    event: EPollEvent,
}

// for the epoll machamic
pub struct EPollInstance {
    interest: SpinNoIrqLock<BTreeMap<usize, EPollFd>>,
    ready: SpinNoIrqLock<Vec<(usize, EPollEvent)>>,
    file_inner: FileInner, 
}

impl EPollInstance  {
    pub fn new(fd_flags: FdFlags) -> Self {
        let o_flags = match fd_flags {
            FdFlags::CLOEXEC => OpenFlags::O_CLOEXEC,
            _  => OpenFlags::empty(),
        };

        Self { 
            interest: SpinNoIrqLock::new(BTreeMap::new()),
            ready: SpinNoIrqLock::new(Vec::new()),
            file_inner: FileInner { 
                dentry: TmpDentry::new("", None),
                offset: AtomicUsize::new(0),
                flags: crate::fs::vfs::file::FileFlags::new(o_flags)
            }
        }
    }

    pub fn add(&self, fd: usize, event: EPollEvent, file: Arc<dyn File>) -> Result<(), SysError> {
        let mut list = self.interest.lock();
        if list.contains_key(&fd) {
            return Err(SysError::EEXIST)
        }
        list.insert(fd, EPollFd { file, event });
        Ok(()) 
    }

    pub fn remove(&self, fd: usize) -> Result<(), SysError> {
        let mut list = self.interest.lock();
        if !list.contains_key(&fd) {
            return Err(SysError::ENOENT)
        }
        list.remove(&fd);
        Ok(())
    }

    pub fn modify(&self, fd: usize, event: EPollEvent) -> Result<(), SysError> {
        let mut list = self.interest.lock();
        if !list.contains_key(&fd) {
            return Err(SysError::ENOENT)
        }
        if let Some(epoll_fd) = list.get_mut(&fd) {
            epoll_fd.event = event;
        } else {
            return Err(SysError::ENOENT)
        }
        Ok(())
    }
    /// try to fill the event vec as much as possible
    pub fn get_ready(&self, event_vec: &mut [EPollEvent]) -> usize {
        let ready_list = self.ready.lock();
        let get_size = cmp::min(event_vec.len(), ready_list.len());
        for i in 0..get_size {
            event_vec[i] = ready_list[i].1;
        }
        get_size
    }
}

unsafe impl Send for EPollInstance {}
unsafe impl Sync for EPollInstance {}

#[async_trait]
impl File for EPollInstance {
    async fn read(&self, _buf: &mut [u8]) -> Result<usize, SysError> {
        Err(SysError::EBADF)
    }
    async fn write(&self, _buf: &[u8]) -> Result<usize, SysError> {
        Err(SysError::EBADF)
    }
    async fn read_at(&self, _offset: usize, _buf: &mut [u8]) -> Result<usize, SysError> {
        Err(SysError::EBADF)
    }
    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        let inode = self.dentry().unwrap().inode().unwrap();
        let size = inode.cache_write_at(offset, buf).unwrap();
        Ok(size)
    }
    fn readable(&self) -> bool { false }
    fn writable(&self) -> bool { false }
    fn file_inner(&self) -> &FileInner { &self.file_inner }
}


pub fn sys_epoll_create(size: isize) -> SysResult {
    if size < 0 {
        return Err(SysError::EINVAL)
    }
    let task = current_task().unwrap().clone();
    let fd = task.with_mut_fd_table(|t| t.alloc_fd())?;
    let epoll_inst = Arc::new(EPollInstance::new(FdFlags::empty()));
    let fd_info = FdInfo {
        file: epoll_inst,
        flags: FdFlags::empty(),
    };
    task.with_mut_fd_table(|t| t.put_file(fd, fd_info))?;
    log::info!("task {} get epoll instance fd {}", task.tid(), fd);
    Ok(fd as isize)
}

pub fn sys_epoll_create1(flags: usize) -> SysResult {
    const EPOLL_CLOEXEC: usize = OpenFlags::O_CLOEXEC.bits() as usize;
    match flags {
        0 => sys_epoll_create(1),
        EPOLL_CLOEXEC => {
            let task = current_task().unwrap().clone();
            let fd = task.with_mut_fd_table(|t| t.alloc_fd())?;
            let epoll_inst = Arc::new(EPollInstance::new(FdFlags::CLOEXEC));
            let fd_info = FdInfo {
                file: epoll_inst,
                flags: FdFlags::CLOEXEC,
            };
            task.with_mut_fd_table(|t| t.put_file(fd, fd_info))?;
            log::info!("task {} get epoll instance fd {}", task.tid(), fd);
            Ok(fd as isize)
        }
        _ => Err(SysError::EINVAL)
    }
}

const EPOLL_CTL_ADD: usize = 1;
const EPOLL_CTL_DEL: usize = 2;
const EPOLL_CTL_MOD: usize = 3;


pub fn sys_epoll_ctl(epfd: usize, op: usize, fd: usize, event_ptr: usize) -> SysResult {
    if fd == epfd || event_ptr == 0 {
        return Err(SysError::EINVAL)
    }
    let task = current_task().unwrap().clone();
    let epoll_inst = task.with_fd_table(|t| t.get_file(epfd))?;
    let epoll_inst = epoll_inst.downcast_ref::<EPollInstance>().ok_or(SysError::EINVAL)?;
    let file = task.with_fd_table(|t| t.get_file(fd))?;
    let event_ptr = UserPtrRaw::new(event_ptr as *const EPollEvent)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
    let event = *event_ptr.to_ref();
    match op {
        EPOLL_CTL_ADD => {
            epoll_inst.add(fd, event, file)?;
        }
        EPOLL_CTL_DEL => {
            epoll_inst.remove(fd)?;
        }
        EPOLL_CTL_MOD => {
            epoll_inst.modify(fd, event)?;
        }
        _ => return Err(SysError::EINVAL)
    }
    Ok(0)
}

/// poll the fds from epoll instance
/// poll from the interest list,
/// once the fd is finish, place it in ready list 
pub struct EPollFuture {
    epoll_inst: Arc<EPollInstance>,
}

impl Future for EPollFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        for (fd, epoll_fd) in self.epoll_inst.interest.lock().iter() {
            let file = epoll_fd.file.clone();
            let events = epoll_fd.event.events;
            let r = unsafe {
                Pin::new_unchecked(&mut file.epoll(events))
                .poll(cx)
            };
            match r {
                Poll::Pending => unreachable!(),
                Poll::Ready(result) => {
                    let mut ret_event = epoll_fd.event;
                    ret_event.events = result;
                    self.epoll_inst.ready.lock().push((*fd, ret_event));
                }
            }
        }
        Poll::Ready(())
    }
}

pub async fn sys_epoll_pwait(epfd: usize, events_ptr: usize, maxenvets: usize, timeout: usize, sigmask_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let ep_inst_file = task.with_fd_table(|t| t.get_file(epfd))?;
    let ep_inst = match ep_inst_file.downcast_arc::<EPollInstance>() {
        Ok(inst) => inst,
        _ => return Err(SysError::EINVAL)
    };
    if (maxenvets as isize) <= 0 {
        return Err(SysError::EINVAL)
    }
    let events = UserSliceRaw::new(events_ptr as *mut EPollEvent, maxenvets)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    // check the ready list, if not empty, return immediately
    match ep_inst.clone().get_ready(events.to_mut()) {
        0 => {},
        nfds => return Ok(nfds as isize)
    }
     
    // no ready events, start to wait
    let timeout = match timeout {
        0 => return Ok(0), // return immediately, even no ready event
        -1 => None,
        t => Some(TimeSpec::from_ms(t)),
    };

    let old_sigmask = task.sig_manager.lock().get_sigmask();
    let mut new_sigmask = old_sigmask;
    if sigmask_ptr != 0 {
        let sigmask_ptr = UserPtrRaw::new(sigmask_ptr as *const SigSet)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
        new_sigmask = *sigmask_ptr.to_ref();
    }
    task.sig_manager.lock().set_sigmask(new_sigmask);
    
    let intr_future = IntrBySignalFuture { task: task.clone(), mask: new_sigmask };
    let epoll_future = EPollFuture { epoll_inst: ep_inst.clone() };

    task.set_interruptable();
    task.set_wake_up_sigs(!new_sigmask);

    if let Some(timeout) = timeout {
        // select from intr and timedtask and epoll event
        let timed_future = TimedTaskFuture::new(
            timeout.into(), 
            epoll_future
        );
        let sel_res = Select2Futures::new(timed_future, intr_future).await;
        // wake up, should restore states before return to user
        task.set_running();
        task.sig_manager.lock().set_sigmask(old_sigmask);
        match sel_res {
            SelectOutput::Output1(_) => {
                let nfds = ep_inst.get_ready(events.to_mut());
                return Ok(nfds as isize)
            }
            SelectOutput::Output2(_) => return Err(SysError::EINTR)
        }
    } else {
        // select from intr and epoll event
        let sel_res = Select2Futures::new(epoll_future, intr_future).await;
        task.set_running();
        task.sig_manager.lock().set_sigmask(old_sigmask);
        match sel_res {
            SelectOutput::Output1(_) => {
                let nfds = ep_inst.get_ready(events.to_mut());
                return Ok(nfds as isize)
            }
            SelectOutput::Output2(_) => return Err(SysError::EINTR)
        }
    }
}

/// msg queue concernign
type MqName = alloc::string::String;

struct MqRegistry {
    queues: BTreeMap<MqName, Arc<MessageQueue>>,
}

static MQ_REGISTRY: Lazy<Mutex<MqRegistry>> = Lazy::new(|| Mutex::new(MqRegistry {
    queues: BTreeMap::new(),
}));


pub fn sys_mq_open(name_ptr: usize, oflag: i32, _mode: u32, attr_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    let current_uid = task.euid();
    log::info!("curent_uid: {}", current_uid);
    let name_user_ptr = UserPtrRaw::new(name_ptr as *const u8);

    let name = user_path_to_string(name_user_ptr, &mut task.get_vm_space().lock())?;
    log::info!("paramter name: {}", name);
    if name.is_empty() || name[1..].contains('/'){ 
        return Err(SysError::EINVAL);
    }
    log::info!("name start ok");
    const NAME_MAX: usize = 255;
    if name.len() > NAME_MAX {
        return Err(SysError::ENAMETOOLONG);
    }
    log::info!("name length ok");
    // log::info!("[mq] open: name='{}', oflag={}", name, oflag);

    let mut registry = MQ_REGISTRY.lock();
    let queue_exists = registry.queues.contains_key(&name);
    let create = (oflag & OpenFlags::O_CREAT.bits()) != 0;

    let queue = if create {
        log::info!("have create flag");
        if queue_exists {
            let queue = registry.queues.get(&name).unwrap().clone();
            if current_uid != 0 && queue.owner_uid != current_uid {
                log::info!("current_uid: {}, queue.owner_uid: {}", current_uid, queue.owner_uid);
                return Err(SysError::EACCES);
            }
            // --- 创建新队列的逻辑 ---
            if oflag & OpenFlags::O_EXCL.bits() != 0 {
                log::warn!("[mq] open: queue '{}' already exists, have oEXL flag", name);
                return Err(SysError::EEXIST); // 队列已存在且指定了 O_EXCL
            }
            // 直接打开现有队列
            queue
        }
         else {
            // 创建新队列
            let attr = if attr_ptr != 0 {
                let attr_user = UserPtrRaw::new(attr_ptr as *const MqAttr)
                    .ensure_read(&mut task.get_vm_space().lock())
                    .ok_or(SysError::EFAULT)?;
                *attr_user.to_ref()
            } else {
                // 如果 O_CREAT 但未提供 attr，使用默认值
                MqAttr { mq_flags: 0, mq_maxmsg: 10, mq_msgsize: 256 }
            };
            
            // 将 O_NONBLOCK 标志从 oflag 同步到队列属性中
            let mut final_attr = attr;
            if (oflag & OpenFlags::O_NONBLOCK.bits()) != 0 {
                final_attr.mq_flags |= OpenFlags::O_NONBLOCK.bits() as i64;
            }
            if !final_attr.is_valid(){
                return Err(SysError::EINVAL);
            }
            log::info!("final attr ok");
            let new_queue = Arc::new(MessageQueue::new(final_attr, current_uid));
            registry.queues.insert(name, new_queue.clone());
            new_queue
        }
    } else {
        if !queue_exists {
            log::warn!("have no create flag, but queue '{}' not exists", name);
            return Err(SysError::ENOENT); // 队列不存在且未指定 O_CREAT
        }
        let queue = registry.queues.get(&name).unwrap().clone();
        let queue_owner_uid = queue.owner_uid;
        if current_uid != 0 && current_uid != queue_owner_uid {
            log::info!("current_uid: {}, queue.owner_uid: {}", current_uid, queue_owner_uid);
            return Err(SysError::EACCES);
        }
        queue
    };
    let fd = task.with_mut_fd_table(|table| -> SysResult{
        let fd = table.alloc_fd()?;
        table.put_file(fd, FdInfo {
            file: queue.clone(),
            flags: FdFlags::empty(),
        })?;
        Ok(fd as isize)
    })?;
    Ok(fd as isize)
}


// ------------------------ sys_mq_unlink ------------------------
pub fn sys_mq_unlink(name_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
   let name_user_ptr = UserPtrRaw::new(name_ptr as *const u8);

    let name = user_path_to_string(name_user_ptr, &mut task.get_vm_space().lock())?;
    const NAME_MAX: usize = 255;
    if name.len() > NAME_MAX {
        return Err(SysError::ENAMETOOLONG);
    }
    let current_uid = task.euid();
    log::info!("unlink paramter name: {}", name);
    let mut registry = MQ_REGISTRY.lock();
    if let Some(queue) = registry.queues.get(&name) {
        if current_uid != 0 && queue.owner_uid != current_uid {
            return Err(SysError::EACCES);
        }else {
            registry.queues.remove(&name);
            return Ok(0);
        }
    } else {
        Err(SysError::ENOENT)
    }
}

// Helper to map MqError to SysError
fn map_mq_error(e: MqError) -> SysError {
    match e {
        MqError::TimedOut => SysError::ETIMEOUT,
        MqError::MsgTooBig => SysError::EMSGSIZE,
        MqError::WouldBlock => SysError::EAGAIN,
        MqError::InvalidHandle => SysError::EBADF,
        MqError::PermissionDenied => SysError::EACCES,
    }
}

// --- 1. mq_getsetattr ---
// POSIX has mq_getattr and mq_setattr. We can combine them.
// Note: POSIX mq_setattr can only change mq_flags. Other changes are ignored.
pub fn sys_mq_getsetattr(handle: usize, new_attr_ptr: usize, old_attr_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    let queue = task.with_fd_table(|table|{
        table.get_file(handle)})?
    .downcast_arc::<MessageQueue>().map_err(|_| SysError::EINVAL)?;
    let mut vm = task.get_vm_space().lock(); 

    // 如果 old_attr_ptr 非空, 获取当前属性并写入用户空间。
    if old_attr_ptr != 0 {
        let old_attr_user_ptr = UserPtrRaw::new(old_attr_ptr as *mut MqAttr)
            .ensure_write(&mut vm) 
            .ok_or(SysError::EFAULT)?;
        
        let current_attr = queue.inner.lock().attr;

        old_attr_user_ptr.write(current_attr);
    }

    // 如果 new_attr_ptr 非空, 从用户空间读取新属性并设置。
    if new_attr_ptr != 0 {
        let new_attr_user_ptr = UserPtrRaw::new(new_attr_ptr as *const MqAttr)
            .ensure_read(&mut vm)
            .ok_or(SysError::EFAULT)?;
        
        let new_attr = *new_attr_user_ptr.to_ref();
        
        let mut inner = queue.inner.lock();
        inner.attr.mq_flags = new_attr.mq_flags;
    }

    Ok(0)
}

pub fn sys_mq_notify(handle: usize, sevp_ptr: usize) -> SysResult {
    let task = current_task().unwrap();
    let queue = task.with_fd_table(|table|{
        table.get_file(handle)})?
    .downcast_arc::<MessageQueue>().map_err(|_| SysError::EINVAL)?;
    
    if sevp_ptr == 0 {
        queue.inner.lock().notify = None;
    } else {
        // 注册通知，需要读取 sigevent 结构体
        let mut vm = task.get_vm_space().lock();

        // 1. 创建读指针并校验 sigevent 结构
        let sevp_user_ptr = UserPtrRaw::new(sevp_ptr as *const Sigevent) // 使用 libc::sigevent
            .ensure_read(&mut vm)
            .ok_or(SysError::EFAULT)?;

        // 2. 安全地读取 sigevent 内容
        let event = *sevp_user_ptr.to_ref();
        
        match event.sigev_notify {
            SIGEV_SIGNAL | SIGEV_NONE => {}
            _ => {
                log::warn!("unsupported sigev_notify: {}", event.sigev_notify);
                return Err(SysError::EINVAL);
            }
        }

        // 3. 创建并存储注册信息
        let registration = NotifyRegistration {
            task: task.clone(),
            event,
        };

        let mut inner = queue.inner.lock();
        if inner.notify.is_some() {
            return Err(SysError::EBUSY);
        }
        inner.notify = Some(registration);
    }

    Ok(0)
}

fn abs_timespec_to_rel_timeout(ts: &TimeSpec) -> Option<Duration> {
    let abs: Duration = (*ts).into();
    let now = get_current_time_duration(); 

    if abs <= now {
        Some(Duration::from_secs(0))
    } else {
        Some(abs - now)
    }
}

const MSG_MAX_SIZE: usize = 8192;
pub async fn sys_mq_timedsend(handle: usize, msg_ptr: usize, msg_len: usize, msg_prio: usize, timeout_ptr: usize) -> SysResult {
    log::warn!("handle: {}, msg_ptr: {:#x}, msg_len: {}, msg_prio: {}, timeout_ptr: {:#x}", handle, msg_ptr, msg_len, msg_prio, timeout_ptr);
    let task = current_task().unwrap();
    let queue = task.with_fd_table(|table|{
        table.get_file(handle)})?
    .downcast_arc::<MessageQueue>().map_err(|_| SysError::EBADF)?;
    
    let attr_len = queue.inner.lock().attr.mq_msgsize;
    if msg_len >  MSG_MAX_SIZE{
        log::warn!("[sys_mq_timedsend] msg_len: {}, queue.attr.mq_msgsize: {}", msg_len, attr_len);
        return Err(SysError::EMSGSIZE);
    }
    
    let msg_user_slice = UserSliceRaw::new(msg_ptr as *const u8, msg_len)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    let msg_data = msg_user_slice.to_ref();

    // 2. 确定超时时间
    let timeout = if timeout_ptr == 0 {
        None
    } else {
        let timeout_user_ptr = UserPtrRaw::new(timeout_ptr as *const TimeSpec)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let timespec = timeout_user_ptr.to_ref();
        if !timespec.is_valid() {
            log::warn!("[sys_mq_timedsend] invalid timeout: {:?}", timespec);
            return Err(SysError::EINVAL);
        }
        match abs_timespec_to_rel_timeout(&timespec) {
            Some(d) => Some(d),
            None    => Some(Duration::from_secs(0)), // 立即超时
        }
    };
    log::warn!("timeout: {:?}", timeout);
    // 3. 阻塞并执行异步操作 
    // let future = queue.mq_timedsend(&msg_data, msg_prio, timeout);
    // match block_on_mq(future) {
    //     Ok(()) => Ok(0),
    //     Err(e) => Err(map_mq_error(e)),
    // }
    block_on_mq(
        queue.mq_timedsend(&msg_data, msg_prio as u32, timeout)
    ).await?;
    Ok(0)

}

// --- 4. sys_mq_timedreceive / sys_mq_receive (重构) ---
pub async fn sys_mq_timedreceive(handle: usize, msg_ptr: usize, msg_len: usize, msg_prio_ptr: usize, timeout_ptr: usize) -> SysResult {
    log::warn!("handle: {}, msg_ptr: {:#x}, msg_len: {}, msg_prio: {}, timeout_ptr: {:#x}", handle, msg_ptr, msg_len, msg_prio_ptr, timeout_ptr);
    let task = current_task().unwrap();
    let queue = task.with_fd_table(|table|{
        table.get_file(handle)})?
    .downcast_arc::<MessageQueue>().map_err(|_| SysError::EBADF)?;
    
    // 检查用户缓冲区大小
    let attr_len = queue.inner.lock().attr.mq_msgsize;
    if msg_len >  MSG_MAX_SIZE {
        log::warn!("[sys_mq_timedreceive] msg_len: {}, queue.attr.mq_msgsize: {}", msg_len, attr_len);
        return Err(SysError::EMSGSIZE);
    }

    // 1. 确定超时时间 
    let timeout = if timeout_ptr == 0 {
        None
    } else {
        let timeout_user_ptr = UserPtrRaw::new(timeout_ptr as *const TimeSpec)
            .ensure_read(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        let timespec = timeout_user_ptr.to_ref();
        if !timespec.is_valid() {
            log::warn!("[sys_mq_timedsend] invalid timeout: {:?}", timespec);
            return Err(SysError::EINVAL);
        }
        match abs_timespec_to_rel_timeout(&timespec) {
            Some(d) => Some(d),
            None    => Some(Duration::from_secs(0)), // 立即超时
        }
    };
    log::warn!("timeout: {:?}", timeout);
    let (data, priority) = block_on_mq(
        queue.mq_timedreceive(timeout)
    ).await?;
    let msg_buf_user_slice = UserSliceRaw::new(msg_ptr as *mut u8, data.len())
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
    msg_buf_user_slice.to_mut().copy_from_slice(&data);

    // 3.2 如果需要，写入消息优先级
    if msg_prio_ptr != 0 {
        let prio_user_ptr = UserPtrRaw::new(msg_prio_ptr as *mut u32)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?;
        prio_user_ptr.write(priority);
    }

    // 成功时返回消息的长度
    Ok(data.len() as isize)

}


async fn block_on_mq<T, F>(fut: F ) -> Result<T, SysError>
where
    F: core::future::Future<Output = Result<T, MqError>> + Send ,    
{
    let mut fut = Box::pin(fut);
    loop {
        match fut.as_mut().await {
            Ok(res) => return Ok(res),
            Err(MqError::WouldBlock) => {
                log::warn!("[MQ_block_on] EAGAIN");
                suspend_now().await;

                let task = current_task().unwrap();
                let has_signal_flag = task.with_sig_manager(|sig_manager| {
                    let block_sig = sig_manager.blocked_sigs;
                    sig_manager.check_pending_flag(!block_sig | SigSet::SIGKILL | SigSet::SIGALRM)
                });

                if has_signal_flag {
                    log::warn!("[block_on] has signal flag, return EINTR");
                    return Err(SysError::EINTR);
                }
            }
            Err(e) => return Err(map_mq_error(e)),
        }
    }
}

pub async fn sys_epoll_pwait2(epfd: usize, events_ptr: usize, maxenvets: usize, timeout_ptr: usize, sigmask_ptr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let ep_inst_file = task.with_fd_table(|t| t.get_file(epfd))?;
    let ep_inst = match ep_inst_file.downcast_arc::<EPollInstance>() {
        Ok(inst) => inst,
        _ => return Err(SysError::EINVAL)
    };
    if (maxenvets as isize) <= 0 {
        return Err(SysError::EINVAL)
    }
    let events = UserSliceRaw::new(events_ptr as *mut EPollEvent, maxenvets)
        .ensure_write(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;

    // check the ready list, if not empty, return immediately
    match ep_inst.clone().get_ready(events.to_mut()) {
        0 => {},
        nfds => return Ok(nfds as isize)
    }
     
    // no ready events, start to wait
    let timeout = match timeout_ptr {
        0 => None, // return immediately, even no ready event
        _ => {
            let ts_ptr = UserPtrRaw::new(timeout_ptr as *const TimeSpec)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?;
            Some(*ts_ptr.to_ref())
        }
    };

    let old_sigmask = task.sig_manager.lock().get_sigmask();
    let mut new_sigmask = old_sigmask;
    if sigmask_ptr != 0 {
        let sigmask_ptr = UserPtrRaw::new(sigmask_ptr as *const SigSet)
        .ensure_read(&mut task.get_vm_space().lock())
        .ok_or(SysError::EFAULT)?;
        new_sigmask = *sigmask_ptr.to_ref();
    }
    task.sig_manager.lock().set_sigmask(new_sigmask);
    
    let intr_future = IntrBySignalFuture { task: task.clone(), mask: new_sigmask };
    let epoll_future = EPollFuture { epoll_inst: ep_inst.clone() };

    task.set_interruptable();
    task.set_wake_up_sigs(!new_sigmask);

    if let Some(timeout) = timeout {
        // select from intr and timedtask and epoll event
        let timed_future = TimedTaskFuture::new(
            timeout.into(), 
            epoll_future
        );
        let sel_res = Select2Futures::new(timed_future, intr_future).await;
        // wake up, should restore states before return to user
        task.set_running();
        task.sig_manager.lock().set_sigmask(old_sigmask);
        match sel_res {
            SelectOutput::Output1(_) => {
                let nfds = ep_inst.get_ready(events.to_mut());
                return Ok(nfds as isize)
            }
            SelectOutput::Output2(_) => return Err(SysError::EINTR)
        }
    } else {
        // select from intr and epoll event
        let sel_res = Select2Futures::new(epoll_future, intr_future).await;
        task.set_running();
        task.sig_manager.lock().set_sigmask(old_sigmask);
        match sel_res {
            SelectOutput::Output1(_) => {
                let nfds = ep_inst.get_ready(events.to_mut());
                return Ok(nfds as isize)
            }
            SelectOutput::Output2(_) => return Err(SysError::EINTR)
        }
    }
}
