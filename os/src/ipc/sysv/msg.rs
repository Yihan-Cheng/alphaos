//! System V message queues and their Linux 64-bit user ABI.
use alloc::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Weak},
    vec::Vec,
};
use core::{future::poll_fn, mem::size_of, task::Poll};

use crate::{
    mm::{UserPtrRaw, UserSliceRaw},
    signal::SigSet,
    sync::mutex::SpinNoIrqLock,
    syscall::{SysError, SysResult},
    task::{current_task, task::TaskControlBlock},
    timer::realtime_now,
};

use super::{IpcPerm, IPC_PRIVATE};

const IPC_CREAT: i32 = 0o1000;
const IPC_EXCL: i32 = 0o2000;
const IPC_NOWAIT: i32 = 0o4000;
const MSG_NOERROR: i32 = 0o10000;
const MSG_EXCEPT: i32 = 0o20000;
const MSG_COPY: i32 = 0o40000;
const IPC_RMID: i32 = 0;
const IPC_SET: i32 = 1;
const IPC_STAT: i32 = 2;
const IPC_INFO: i32 = 3;
const MSG_STAT: i32 = 11;
const MSG_INFO: i32 = 12;
const MSG_STAT_ANY: i32 = 13;

const MAX_MESSAGE: usize = 8192;
const DEFAULT_BYTES: usize = 16384;
const MAX_QUEUE_BYTES: usize = 1024 * 1024;
const MAX_QUEUES: usize = 1024;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MessageStat {
    perm: IpcPerm,
    send_time: i64,
    receive_time: i64,
    change_time: i64,
    bytes: u64,
    count: u64,
    max_bytes: u64,
    last_sender: i32,
    last_receiver: i32,
    reserved: [u64; 2],
}

const _: () = assert!(size_of::<MessageStat>() == 120);

#[repr(C)]
struct MessageInfo {
    pool: i32,
    map: i32,
    max: i32,
    max_bytes: i32,
    max_queues: i32,
    segment_size: i32,
    total: i32,
    segments: u16,
    pad: u16,
}

struct Message {
    kind: isize,
    data: Vec<u8>,
}

#[derive(Default)]
struct Registry {
    queues: BTreeMap<i32, Arc<SpinNoIrqLock<Queue>>>,
    keys: BTreeMap<i32, i32>,
    last_id: i32,
}

struct Queue {
    removed: bool,
    stat: MessageStat,
    messages: VecDeque<Message>,
    waiters: BTreeMap<usize, Weak<TaskControlBlock>>,
}

static REGISTRY: SpinNoIrqLock<Registry> = SpinNoIrqLock::new(Registry {
    queues: BTreeMap::new(),
    keys: BTreeMap::new(),
    last_id: 0,
});

impl Queue {
    fn check_access(&self, task: &TaskControlBlock, mode: u32) -> Result<(), SysError> {
        if self.removed {
            return Err(SysError::EIDRM);
        }
        let perm = &self.stat.perm;
        let uid = task.euid() as u32;
        let gid = task.egid() as u32;
        let shift = if uid == perm.uid || uid == perm.cuid {
            6
        } else if gid == perm.gid || gid == perm.cgid {
            3
        } else {
            0
        };
        if uid != 0 && (perm.mode >> shift) & mode != mode {
            return Err(SysError::EACCES);
        }
        Ok(())
    }

    fn check_owner(&self, task: &TaskControlBlock) -> Result<(), SysError> {
        let uid = task.euid() as u32;
        if uid == 0 || uid == self.stat.perm.uid || uid == self.stat.perm.cuid {
            Ok(())
        } else {
            Err(SysError::EPERM)
        }
    }

    fn pick_message(&self, kind: isize, flags: i32) -> Option<usize> {
        if flags & MSG_COPY != 0 {
            return (kind >= 0 && (kind as usize) < self.messages.len()).then_some(kind as usize);
        }
        if kind < 0 {
            return self
                .messages
                .iter()
                .enumerate()
                .filter(|(_, m)| m.kind as usize <= kind.unsigned_abs())
                .min_by_key(|(_, m)| m.kind)
                .map(|(i, _)| i);
        }
        self.messages.iter().position(|m| {
            kind == 0
                || if flags & MSG_EXCEPT != 0 {
                    m.kind != kind
                } else {
                    m.kind == kind
                }
        })
    }
}

fn queue(id: i32) -> Result<Arc<SpinNoIrqLock<Queue>>, SysError> {
    REGISTRY
        .lock()
        .queues
        .get(&id)
        .cloned()
        .ok_or(SysError::EINVAL)
}

fn wake_waiters(waiters: BTreeMap<usize, Weak<TaskControlBlock>>) {
    for waiter in waiters.into_values().filter_map(|task| task.upgrade()) {
        waiter.wake();
    }
}

pub fn sys_msgget(key: i32, flags: i32) -> SysResult {
    let task = current_task().unwrap();
    let mut registry = REGISTRY.lock();
    if key != IPC_PRIVATE {
        if let Some(id) = registry.keys.get(&key).copied() {
            if flags & (IPC_CREAT | IPC_EXCL) == IPC_CREAT | IPC_EXCL {
                return Err(SysError::EEXIST);
            }
            let mode = flags as u32;
            let requested = (mode | (mode >> 3) | (mode >> 6)) & 7;
            registry.queues[&id].lock().check_access(&task, requested)?;
            return Ok(id as isize);
        }
        if flags & IPC_CREAT == 0 {
            return Err(SysError::ENOENT);
        }
    }
    if registry.queues.len() >= MAX_QUEUES {
        return Err(SysError::ENOSPC);
    }
    let id = loop {
        registry.last_id = registry.last_id.checked_add(1).unwrap_or(1);
        if !registry.queues.contains_key(&registry.last_id) {
            break registry.last_id;
        }
    };
    let uid = task.euid() as u32;
    let gid = task.egid() as u32;
    let stat = MessageStat {
        perm: IpcPerm {
            key,
            uid,
            gid,
            cuid: uid,
            cgid: gid,
            mode: flags as u32 & 0o777,
            ..IpcPerm::default()
        },
        send_time: 0,
        receive_time: 0,
        change_time: realtime_now().as_secs() as i64,
        bytes: 0,
        count: 0,
        max_bytes: DEFAULT_BYTES as u64,
        last_sender: 0,
        last_receiver: 0,
        reserved: [0; 2],
    };
    registry.queues.insert(
        id,
        Arc::new(SpinNoIrqLock::new(Queue {
            removed: false,
            stat,
            messages: VecDeque::new(),
            waiters: BTreeMap::new(),
        })),
    );
    if key != IPC_PRIVATE {
        registry.keys.insert(key, id);
    }
    Ok(id as isize)
}

pub fn sys_msgctl(id: i32, command: i32, buf: usize) -> SysResult {
    let task = current_task().unwrap();
    if command == IPC_INFO || command == MSG_INFO {
        let registry = REGISTRY.lock();
        let mut info = MessageInfo {
            pool: 0,
            map: 0,
            max: MAX_MESSAGE as i32,
            max_bytes: DEFAULT_BYTES as i32,
            max_queues: MAX_QUEUES as i32,
            segment_size: 16,
            total: 0,
            segments: 0,
            pad: 0,
        };
        if command == MSG_INFO {
            info.pool = registry.queues.len() as i32;
            for entry in registry.queues.values() {
                let entry = entry.lock();
                info.map += entry.stat.count as i32;
                info.total += entry.stat.bytes as i32;
            }
        }
        let highest = registry.queues.keys().next_back().copied().unwrap_or(0);
        drop(registry);
        UserPtrRaw::new(buf as *mut MessageInfo)
            .ensure_write(&mut task.get_vm_space().lock())
            .ok_or(SysError::EFAULT)?
            .write(info);
        return Ok(highest as isize);
    }
    let entry = queue(id)?;
    match command {
        IPC_STAT | MSG_STAT | MSG_STAT_ANY => {
            let q = entry.lock();
            if command != MSG_STAT_ANY {
                q.check_access(&task, 4)?;
            } else if q.removed {
                return Err(SysError::EIDRM);
            }
            let stat = q.stat;
            drop(q);
            UserPtrRaw::new(buf as *mut MessageStat)
                .ensure_write(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?
                .write(stat);
            Ok(if command == IPC_STAT { 0 } else { id as isize })
        }
        IPC_SET => {
            let mut q = entry.lock();
            q.check_owner(&task)?;
            if q.removed {
                return Err(SysError::EIDRM);
            }
            let new = *UserPtrRaw::new(buf as *const MessageStat)
                .ensure_read(&mut task.get_vm_space().lock())
                .ok_or(SysError::EFAULT)?
                .to_ref();
            if new.max_bytes > MAX_QUEUE_BYTES as u64
                || (new.max_bytes > DEFAULT_BYTES as u64
                    && new.max_bytes > q.stat.max_bytes
                    && task.euid() != 0)
            {
                return Err(SysError::EPERM);
            }
            q.stat.max_bytes = new.max_bytes;
            q.stat.perm.mode = new.perm.mode & 0o777;
            q.stat.perm.uid = new.perm.uid;
            q.stat.perm.gid = new.perm.gid;
            q.stat.change_time = realtime_now().as_secs() as i64;
            let waiters = core::mem::take(&mut q.waiters);
            drop(q);
            wake_waiters(waiters);
            Ok(0)
        }
        IPC_RMID => {
            let mut registry = REGISTRY.lock();
            let mut q = entry.lock();
            q.check_owner(&task)?;
            if q.removed {
                return Err(SysError::EIDRM);
            }
            q.removed = true;
            registry.queues.remove(&id);
            if q.stat.perm.key != IPC_PRIVATE {
                registry.keys.remove(&q.stat.perm.key);
            }
            q.messages.clear();
            let waiters = core::mem::take(&mut q.waiters);
            drop(q);
            drop(registry);
            wake_waiters(waiters);
            Ok(0)
        }
        _ => Err(SysError::EINVAL),
    }
}

async fn queue_operation(
    task: &Arc<TaskControlBlock>,
    entry: &SpinNoIrqLock<Queue>,
    flags: i32,
    would_block: SysError,
    mut attempt: impl FnMut(&mut Queue) -> Result<Option<isize>, SysError>,
) -> SysResult {
    let mut sleeping = false;
    let result = poll_fn(|_| {
        if sleeping {
            let manager = task.sig_manager.lock();
            let deliverable = (!(manager.blocked_sigs | manager.ignored_sets()))
                | SigSet::SIGKILL
                | SigSet::SIGSTOP;
            if manager.check_pending_flag(deliverable) {
                return Poll::Ready(Err(SysError::EINTR));
            }
        }
        let mut q = entry.lock();
        match attempt(&mut q) {
            Ok(Some(value)) => {
                q.waiters.remove(&task.tid());
                let waiters = core::mem::take(&mut q.waiters);
                drop(q);
                wake_waiters(waiters);
                Poll::Ready(Ok(value))
            }
            Ok(None) if flags & IPC_NOWAIT != 0 => Poll::Ready(Err(would_block)),
            Ok(None) => {
                q.waiters.insert(task.tid(), Arc::downgrade(task));
                drop(q);
                if !sleeping {
                    task.set_interruptable();
                    let mask = task.sig_manager.lock().get_sigmask();
                    task.set_wake_up_sigs(!mask);
                    sleeping = true;
                    // A signal may have arrived just before the task became interruptible.
                    task.wake();
                }
                Poll::Pending
            }
            Err(err) => Poll::Ready(Err(err)),
        }
    })
    .await;
    if sleeping {
        entry.lock().waiters.remove(&task.tid());
        task.set_running();
    }
    result
}

pub async fn sys_msgsnd(id: i32, buf: usize, size: usize, flags: i32) -> SysResult {
    if size > MAX_MESSAGE {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let entry = queue(id)?;
    entry.lock().check_access(&task, 2)?;
    let mut message = {
        let mut vm = task.get_vm_space().lock();
        let kind = *UserPtrRaw::new(buf as *const isize)
            .ensure_read(&mut vm)
            .ok_or(SysError::EFAULT)?
            .to_ref();
        if kind <= 0 {
            return Err(SysError::EINVAL);
        }
        let mut data = Vec::new();
        if size != 0 {
            let text = buf
                .checked_add(size_of::<isize>())
                .ok_or(SysError::EFAULT)?;
            let bytes = UserSliceRaw::new(text as *const u8, size)
                .ensure_read(&mut vm)
                .ok_or(SysError::EFAULT)?;
            data.try_reserve_exact(size).map_err(|_| SysError::ENOMEM)?;
            data.extend_from_slice(bytes.to_ref());
        }
        Some(Message { kind, data })
    };
    queue_operation(&task, &entry, flags, SysError::EAGAIN, |q| {
        q.check_access(&task, 2)?;
        if q.stat.bytes + size as u64 > q.stat.max_bytes || q.stat.count >= q.stat.max_bytes {
            return Ok(None);
        }
        q.messages.try_reserve(1).map_err(|_| SysError::ENOMEM)?;
        q.messages.push_back(message.take().unwrap());
        q.stat.count += 1;
        q.stat.bytes += size as u64;
        q.stat.last_sender = task.pid() as i32;
        q.stat.send_time = realtime_now().as_secs() as i64;
        Ok(Some(0))
    })
    .await
}

pub async fn sys_msgrcv(id: i32, buf: usize, size: usize, kind: isize, flags: i32) -> SysResult {
    if size > isize::MAX as usize
        || (flags & MSG_COPY != 0 && (flags & IPC_NOWAIT == 0 || flags & MSG_EXCEPT != 0))
    {
        return Err(SysError::EINVAL);
    }
    let task = current_task().unwrap().clone();
    let entry = queue(id)?;
    queue_operation(&task, &entry, flags, SysError::ENOMSG, |q| {
        q.check_access(&task, 4)?;
        let Some(index) = q.pick_message(kind, flags) else {
            return Ok(None);
        };
        let msg = &q.messages[index];
        if msg.data.len() > size && flags & MSG_NOERROR == 0 {
            return Err(SysError::E2BIG);
        }
        let len = msg.data.len().min(size);
        {
            let mut vm = task.get_vm_space().lock();
            let dest = UserPtrRaw::new(buf as *mut isize)
                .ensure_write(&mut vm)
                .ok_or(SysError::EFAULT)?;
            if len != 0 {
                let text = buf
                    .checked_add(size_of::<isize>())
                    .ok_or(SysError::EFAULT)?;
                let bytes = UserSliceRaw::new(text as *mut u8, len)
                    .ensure_write(&mut vm)
                    .ok_or(SysError::EFAULT)?;
                bytes.to_mut().copy_from_slice(&msg.data[..len]);
            }
            dest.write(msg.kind);
        }
        if flags & MSG_COPY == 0 {
            let msg = q.messages.remove(index).unwrap();
            q.stat.count -= 1;
            q.stat.bytes -= msg.data.len() as u64;
            q.stat.last_receiver = task.pid() as i32;
            q.stat.receive_time = realtime_now().as_secs() as i64;
        }
        Ok(Some(len as isize))
    })
    .await
}
