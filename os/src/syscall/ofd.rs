//! Advisory byte-range locks owned by open file descriptions.
//! The file pins its inode. A Weak owner prevents tmpfs recycling a
//! locked description and cannot keep the last close from running.
use alloc::{sync::{Arc, Weak}, vec::Vec};
use core::{future::poll_fn, sync::atomic::{AtomicBool, Ordering}, task::{Poll, Waker}};
use crate::{
    fs::{ext4::{Ext4File, Ext4Inode}, tmpfs::file::TmpFile, vfs::{File, inode::InodeMode}, OpenFlags},
    mm::UserSliceRaw, sync::mutex::SpinNoIrqLock, task::current_task,
};
use super::{SysError, SysResult};

const GETLK: usize = 36;
const SETLKW: usize = 38;
const READ: i16 = 0;
const WRITE: i16 = 1;
const UNLOCK: i16 = 2;
const MAX_RANGES: usize = 1024;
const MAX_WAITERS: usize = 256;

#[inline]
pub(super) fn handles(op: usize) -> bool { (GETLK..=SETLKW).contains(&op) }

// The two supported LP64 ABIs have the same offsets. Spell out the
// padding so an unaligned GETLK copy never exposes kernel stack bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Flock {
    kind: i16, whence: i16, pad: i32,
    start: i64, len: i64, pid: i32, tail: i32,
}
const _: () = assert!(core::mem::size_of::<Flock>() == 32);

#[derive(Clone, Copy)]
struct Range { lo: i64, hi: i64, kind: i16 }

impl Range {
    fn parse(f: Flock, file: &dyn File) -> Result<Self, SysError> {
        let base = match f.whence {
            0 => 0,
            1 => file.pos(),
            2 => file.size(),
            _ => return Err(SysError::EINVAL),
        };
        let start = i64::try_from(base).ok().and_then(|n| n.checked_add(f.start))
            .ok_or(SysError::EOVERFLOW)?;
        if start < 0 { return Err(SysError::EINVAL); }
        let (lo, hi) = match f.len {
            0 => (start, i64::MAX),
            n if n < 0 => (start + n, start - 1),
            n => (start, start.checked_add(n - 1).ok_or(SysError::EOVERFLOW)?),
        };
        if lo < 0 { return Err(SysError::EINVAL); }
        Ok(Self { lo, hi, kind: f.kind })
    }

    fn overlaps(self, other: Self) -> bool { self.lo <= other.hi && other.lo <= self.hi }
}

#[derive(Clone)]
struct Held {
    inode: usize,
    owner: Weak<dyn File>,
    range: Range,
}

impl Held {
    fn owner_id(&self) -> usize { self.owner.as_ptr() as *const () as usize }
}

struct Waiter { tid: usize, wake: Waker }
struct Table { held: Vec<Held>, waiters: Vec<Waiter> }
static TABLE: SpinNoIrqLock<Table> = SpinNoIrqLock::new(Table {
    held: Vec::new(), waiters: Vec::new(),
});
static ACTIVE: AtomicBool = AtomicBool::new(false);

impl Table {
    fn conflict(&self, inode: usize, owner: usize, range: Range) -> Option<Range> {
        self.held.iter().filter(|h| h.inode == inode && h.owner_id() != owner
            && (range.kind == WRITE || h.range.kind == WRITE) && range.overlaps(h.range))
            .map(|h| h.range).min_by_key(|r| r.lo)
    }

    // Per owner the intervals are disjoint and adjacent equal modes
    // coalesce. One replacement can split at most one old interval.
    // Compute the exact additional space and reserve it before mutation.
    fn replace(&mut self, inode: usize, file: &Arc<dyn File>, mut r: Range)
        -> Result<Vec<Waiter>, SysError>
    {
        let owner = Arc::as_ptr(file) as *const () as usize;
        let mine = |h: &Held| h.inode == inode && h.owner_id() == owner;
        let mut size = self.held.len() + usize::from(r.kind != UNLOCK);
        for h in self.held.iter().filter(|h| mine(h)) {
            let old = h.range;
            if old.kind == r.kind && r.lo <= old.hi.saturating_add(1)
                && old.lo <= r.hi.saturating_add(1)
            {
                r.lo = old.lo.min(r.lo);
                r.hi = old.hi.max(r.hi);
            }
        }
        let mut changed = false;
        for h in self.held.iter().filter(|h| mine(h) && h.range.overlaps(r)) {
            changed = true;
            size = size - 1 + usize::from(h.range.lo < r.lo) + usize::from(h.range.hi > r.hi);
        }
        if size > MAX_RANGES { return Err(SysError::ENOLCK); }
        self.held.try_reserve(size.saturating_sub(self.held.len())).map_err(|_| SysError::ENOLCK)?;
        let mut tail = None;
        self.held.retain_mut(|h| {
            if !mine(h) || !h.range.overlaps(r) { return true; }
            if h.range.lo < r.lo {
                if h.range.hi > r.hi {
                    let mut right = h.clone();
                    right.range.lo = r.hi + 1;
                    tail = Some(right);
                }
                h.range.hi = r.lo - 1;
                return true;
            }
            if h.range.hi > r.hi {
                h.range.lo = r.hi + 1;
                return true;
            }
            false
        });
        if let Some(right) = tail { self.held.push(right); }
        if r.kind != UNLOCK {
            self.held.push(Held { inode, owner: Arc::downgrade(file), range: r });
        }
        ACTIVE.store(!self.held.is_empty(), Ordering::Release);
        Ok(if changed { core::mem::take(&mut self.waiters) } else { Vec::new() })
    }
}

fn notify(waiters: Vec<Waiter>) {
    for waiter in waiters { waiter.wake.wake(); }
}

// Called before dropping the inode. Never upgrade weak owners or invoke
// callbacks under TABLE. Multiple descriptors sharing a file only reach
// this destructor once, even across fork, exec, dup2 and task teardown.
#[inline]
pub(crate) fn release<T>(file: &T) {
    if ACTIVE.load(Ordering::Acquire) { release_owner(file as *const T as usize); }
}

#[inline(never)]
fn release_owner(owner: usize) {
    let mut table = TABLE.lock();
    let before = table.held.len();
    table.held.retain(|h| h.owner_id() != owner);
    if table.held.len() == before { return; }
    ACTIVE.store(!table.held.is_empty(), Ordering::Release);
    let wake = core::mem::take(&mut table.waiters);
    drop(table);
    notify(wake);
}

struct Registration { tid: usize, armed: bool }

impl Drop for Registration {
    fn drop(&mut self) {
        if !self.armed { return; }
        let mut table = TABLE.lock();
        if let Some(i) = table.waiters.iter().position(|w| w.tid == self.tid) {
            let stale = table.waiters.swap_remove(i);
            drop(table);
            drop(stale);
        }
    }
}

pub(super) async fn lock(fd: usize, op: usize, addr: usize) -> SysResult {
    let task = current_task().unwrap().clone();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    if file.downcast_ref::<TmpFile>().is_none() && file.downcast_ref::<Ext4File>().is_none() { return Err(SysError::EOPNOTSUPP); }
    if file.flags().contains(OpenFlags::O_PATH) { return Err(SysError::EBADF); }
    let inode = file.inode()?;
    if (inode.as_tmp().is_none() && inode.downcast_ref::<Ext4Inode>().is_none()) || inode.inode_type() != InodeMode::FILE {
        return Err(SysError::EOPNOTSUPP);
    }
    let key = Arc::as_ptr(&inode) as *const () as usize;
    let owner = Arc::as_ptr(&file) as *const () as usize;
    let raw = UserSliceRaw::new(addr as *const u8, core::mem::size_of::<Flock>());
    let mut request = {
        let mut vm = task.get_vm_space().lock();
        let src = raw.ensure_read(&mut vm).ok_or(SysError::EFAULT)?;
        // SAFETY: full byte range checked above; every bit pattern is valid.
        unsafe { src.to_ref().as_ptr().cast::<Flock>().read_unaligned() }
    };
    if request.pid != 0 || !matches!(request.kind, READ | WRITE | UNLOCK)
        || (request.kind == UNLOCK && op == GETLK) { return Err(SysError::EINVAL); }
    let range = Range::parse(request, file.as_ref())?;
    if op == GETLK {
        let conflict = TABLE.lock().conflict(key, owner, range);
        if let Some(r) = conflict {
            request.kind = r.kind;
            request.whence = 0;
            request.start = r.lo;
            request.len = if r.hi == i64::MAX { 0 } else { r.hi - r.lo + 1 };
            request.pid = -1;
        } else {
            request.kind = UNLOCK;
        }
        let mut vm = task.get_vm_space().lock();
        let dst = raw.ensure_write(&mut vm).ok_or(SysError::EFAULT)?;
        // SAFETY: the destination covers this full LP64 structure.
        unsafe { dst.to_mut().as_mut_ptr().cast::<Flock>().write_unaligned(request); }
        return Ok(0);
    }
    if range.kind != UNLOCK && !file.allows_stream(range.kind == WRITE) {
        return Err(SysError::EBADF);
    }
    let mut reg = Registration { tid: task.tid(), armed: false };
    let result = poll_fn(|cx| {
        let mut table = TABLE.lock();
        if range.kind == UNLOCK || table.conflict(key, owner, range).is_none() {
            let wake = table.replace(key, &file, range)?;
            drop(table);
            notify(wake);
            return Poll::Ready(Ok(0));
        }
        if op != SETLKW { return Poll::Ready(Err(SysError::EAGAIN)); }
        // Publish the waiter while checking conflict under the same lock.
        // A wake only schedules a retry. Another owner can get there first.
        if !table.waiters.iter().any(|w| w.tid == reg.tid) {
            if table.waiters.len() >= MAX_WAITERS || table.waiters.try_reserve(1).is_err() {
                return Poll::Ready(Err(SysError::ENOLCK));
            }
            table.waiters.push(Waiter { tid: reg.tid, wake: cx.waker().clone() });
        }
        reg.armed = true;
        task.set_interruptable();
        drop(table);
        if task.signal_work.load(Ordering::Acquire) && super::fs::stream_interrupted(&task) {
            return Poll::Ready(Err(SysError::EINTR));
        }
        Poll::Pending
    }).await;
    if reg.armed { task.set_running(); }
    result
}
