//! File access notifications for inode and filesystem marks.
use alloc::{
    boxed::Box,
    collections::VecDeque,
    sync::{Arc, Weak},
    vec::Vec,
};
use async_trait::async_trait;
use core::{future::poll_fn, mem::size_of, sync::atomic::AtomicUsize, task::{Poll, Waker}};

use crate::{
    fs::{file_handle::FileHandle, tmpfs::dentry::TmpDentry, vfs::{file::PollEvents, Dentry, File, FileInner, Inode}, AtFlags, FanotifyFlags, OpenFlags, SuperBlock},
    sync::mutex::SpinNoIrqLock,
    syscall::{at_helper, SysError, SysResult},
    task::{current_task, fs::{FdFlags, FdInfo}},
    utils::get_waker,
};

pub const ACCESS: u64 = 0x01;
pub const MODIFY: u64 = 0x02;
pub const CLOSE_WRITE: u64 = 0x08;
pub const CLOSE_NOWRITE: u64 = 0x10;
pub const OPEN: u64 = 0x20;
const OVERFLOW: u64 = 0x4000;
const EVENT_ON_CHILD: u64 = 0x08000000;
const ONDIR: u64 = 0x40000000;
const EVENTS: u64 = ACCESS | MODIFY | CLOSE_WRITE | CLOSE_NOWRITE | OPEN;

const ADD: u32 = 0x001;
const REMOVE: u32 = 0x002;
const DONT_FOLLOW: u32 = 0x004;
const ONLYDIR: u32 = 0x008;
const MOUNT: u32 = 0x010;
const IGNORED_MASK: u32 = 0x020;
const IGNORED_SURV_MODIFY: u32 = 0x040;
const FLUSH: u32 = 0x080;
const FILESYSTEM: u32 = 0x100;
const MAX_EVENTS: usize = 16384;
const MAX_MARKS: usize = 8192;

static GROUPS: SpinNoIrqLock<Vec<Weak<Group>>> = SpinNoIrqLock::new(Vec::new());

enum Subject {
    Inode(Weak<dyn Inode>),
    Mount(Weak<dyn SuperBlock>),
    Filesystem(Weak<dyn SuperBlock>),
}

impl Subject {
    fn kind(&self) -> u32 {
        match self {
            Self::Inode(_) => 0,
            Self::Mount(_) => MOUNT,
            Self::Filesystem(_) => FILESYSTEM,
        }
    }

    fn alive(&self) -> bool {
        match self {
            Self::Inode(inode) => inode.strong_count() != 0,
            Self::Mount(sb) | Self::Filesystem(sb) => sb.strong_count() != 0,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Inode(a), Self::Inode(b)) => a.ptr_eq(b),
            (Self::Mount(a), Self::Mount(b)) | (Self::Filesystem(a), Self::Filesystem(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

struct Mark {
    subject: Subject,
    mask: u64,
    ignore: u64,
    persistent_ignore: bool,
}

struct Event {
    object: Option<Arc<dyn Dentry>>,
    handle: Option<FileHandle>,
    mask: u64,
    pid: i32,
}

#[repr(C)]
struct Metadata {
    event_len: u32,
    version: u8,
    reserved: u8,
    metadata_len: u16,
    mask: u64,
    fd: i32,
    pid: i32,
}

const _: () = assert!(size_of::<Metadata>() == 24);

struct GroupState {
    marks: Vec<Mark>,
    queue: VecDeque<Event>,
    waiters: Vec<Waker>,
}

struct Group {
    inner: FileInner,
    event_flags: OpenFlags,
    report_fid: bool,
    state: SpinNoIrqLock<GroupState>,
}

/// Descriptors delivered with an event must not generate further notifications.
struct EventFile(Arc<dyn File>);

#[async_trait]
impl File for EventFile {
    fn file_inner(&self) -> &FileInner { self.0.file_inner() }
    fn readable(&self) -> bool { self.0.readable() }
    fn writable(&self) -> bool { self.0.writable() }
    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> { self.0.read(buf).await }
    async fn write(&self, buf: &[u8]) -> Result<usize, SysError> { self.0.write(buf).await }
    async fn read_at(&self, offset: usize, buf: &mut [u8]) -> Result<usize, SysError> {
        self.0.read_at(offset, buf).await
    }
    async fn write_at(&self, offset: usize, buf: &[u8]) -> Result<usize, SysError> {
        self.0.write_at(offset, buf).await
    }
}

impl Group {
    fn emit(
        &self, subject: &Weak<dyn Inode>, parent: Option<&Weak<dyn Inode>>,
        sb: Option<&Weak<dyn SuperBlock>>, event: u64, is_dir: bool, object: &Arc<dyn Dentry>, pid: i32,
    ) {
        let mut state = self.state.lock();
        let mut mask = 0;
        let mut ignore = 0;
        state.marks.retain(|mark| mark.subject.alive());
        for mark in &mut state.marks {
            let matched = match &mark.subject {
                Subject::Inode(inode) => inode.ptr_eq(subject)
                    || (mark.mask & EVENT_ON_CHILD != 0 && parent.is_some_and(|p| inode.ptr_eq(p))),
                Subject::Mount(mount) | Subject::Filesystem(mount) => sb.is_some_and(|sb| mount.ptr_eq(sb)),
            };
            if !matched {
                continue;
            }
            if event == MODIFY && !mark.persistent_ignore {
                mark.ignore = 0;
            }
            if !is_dir || mark.mask & ONDIR != 0 {
                mask |= mark.mask & event;
                ignore |= mark.ignore;
            }
        }
        if mask & !ignore == 0 {
            return;
        }
        if state.queue.iter().rev().any(|pending| {
            pending.mask == event && pending.pid == pid
                && pending.object.as_ref().is_some_and(|entry| Arc::ptr_eq(entry, object))
        }) {
            return;
        }
        let count = state.queue.len();
        if count < MAX_EVENTS {
            let handle = if self.report_fid {
                match FileHandle::of(object) {
                    Ok(handle) => Some(handle),
                    Err(_) => return,
                }
            } else {
                None
            };
            state.queue.push_back(Event { object: Some(object.clone()), handle, mask: event, pid });
        } else if count == MAX_EVENTS {
            state.queue.push_back(Event { object: None, handle: None, mask: OVERFLOW, pid: 0 });
        }
        let waiting = core::mem::take(&mut state.waiters);
        drop(state);
        for waker in waiting {
            waker.wake();
        }
    }

    fn mark(&self, command: u32, kind: u32, flags: u32, mask: u64, subject: Option<Subject>) -> SysResult {
        let mut state = self.state.lock();
        state.marks.retain(|mark| mark.subject.alive());
        if command == FLUSH {
            state.marks.retain(|mark| mark.subject.kind() != kind);
            return Ok(0);
        }
        let subject = subject.ok_or(SysError::EINVAL)?;
        let index = state.marks.iter().position(|mark| mark.subject.matches(&subject));
        if command == REMOVE {
            let index = index.ok_or(SysError::ENOENT)?;
            let mark = &mut state.marks[index];
            if flags & IGNORED_MASK != 0 {
                mark.ignore &= !mask;
            } else {
                mark.mask &= !mask;
            }
            if mark.mask == 0 && mark.ignore == 0 {
                state.marks.swap_remove(index);
            }
            return Ok(0);
        }
        let mark = if let Some(index) = index {
            &mut state.marks[index]
        } else if state.marks.len() < MAX_MARKS {
            state.marks.push(Mark { subject, mask: 0, ignore: 0, persistent_ignore: false });
            state.marks.last_mut().unwrap()
        } else {
            return Err(SysError::ENOSPC);
        };
        if flags & IGNORED_MASK != 0 {
            mark.ignore |= mask;
            mark.persistent_ignore |= flags & IGNORED_SURV_MODIFY != 0;
        } else {
            mark.mask |= mask;
        }
        Ok(0)
    }

    fn read_event(&self, event: &Event, output: &mut [u8]) -> Result<usize, SysError> {
        const FID_RECORD_LEN: usize = 28;
        let extra = event.handle.is_some().then_some(FID_RECORD_LEN).unwrap_or(0);
        let len = size_of::<Metadata>() + extra;
        if output.len() < len {
            return Err(SysError::EINVAL);
        }

        let fd = if event.handle.is_none() && event.object.is_some() {
            let object = event.object.as_ref().unwrap();
            let file = object.clone().open(self.event_flags).ok_or(SysError::ENOENT)?;
            file.set_flags(self.event_flags);
            install_file(Arc::new(EventFile(file)), FdFlags::empty())? as i32
        } else {
            -1
        };
        let metadata = Metadata {
            event_len: len as u32,
            version: 3,
            reserved: 0,
            metadata_len: size_of::<Metadata>() as u16,
            mask: event.mask,
            fd,
            pid: event.pid,
        };
        unsafe { (output.as_mut_ptr() as *mut Metadata).write_unaligned(metadata); }
        if let Some(handle) = event.handle {
            let record = &mut output[size_of::<Metadata>()..len];
            record[0] = 1; // FAN_EVENT_INFO_TYPE_FID
            record[1] = 0;
            record[2..4].copy_from_slice(&(FID_RECORD_LEN as u16).to_ne_bytes());
            record[4..8].copy_from_slice(&handle.filesystem_id[0].to_ne_bytes());
            record[8..12].copy_from_slice(&handle.filesystem_id[1].to_ne_bytes());
            record[12..28].copy_from_slice(&handle.encoded());
        }
        Ok(len)
    }
}

#[async_trait]
impl File for Group {
    fn file_inner(&self) -> &FileInner { &self.inner }
    fn readable(&self) -> bool { true }
    fn writable(&self) -> bool { false }

    async fn read(&self, buf: &mut [u8]) -> Result<usize, SysError> {
        let width = size_of::<Metadata>();
        if buf.len() < width {
            return Err(SysError::EINVAL);
        }
        let mut done = 0;
        while done + width <= buf.len() {
            let event = poll_fn(|cx| {
                let mut state = self.state.lock();
                if let Some(event) = state.queue.pop_front() {
                    Poll::Ready(Ok(Some(event)))
                } else if done != 0 {
                    Poll::Ready(Ok(None))
                } else if self.flags().contains(OpenFlags::O_NONBLOCK) {
                    Poll::Ready(Err(SysError::EAGAIN))
                } else {
                    if !state.waiters.iter().any(|old| old.will_wake(cx.waker())) {
                        state.waiters.push(cx.waker().clone());
                    }
                    Poll::Pending
                }
            }).await?;
            let Some(event) = event else { break; };
            match self.read_event(&event, &mut buf[done..]) {
                Ok(len) => done += len,
                Err(err) => {
                    self.state.lock().queue.push_front(event);
                    return if done == 0 { Err(err) } else { Ok(done) };
                }
            }
        }
        Ok(done)
    }

    async fn write(&self, _buf: &[u8]) -> Result<usize, SysError> { Err(SysError::EBADF) }

    async fn base_poll(&self, events: PollEvents) -> PollEvents {
        if !events.contains(PollEvents::IN) {
            return PollEvents::empty();
        }
        let waker = get_waker().await;
        let mut state = self.state.lock();
        if state.queue.is_empty() {
            if !state.waiters.iter().any(|old| old.will_wake(&waker)) {
                state.waiters.push(waker);
            }
            PollEvents::empty()
        } else {
            PollEvents::IN
        }
    }
}

fn install_file(file: Arc<dyn File>, flags: FdFlags) -> Result<usize, SysError> {
    current_task().unwrap().with_mut_fd_table(|table| {
        let fd = table.alloc_fd()?;
        table.put_file(fd, FdInfo { file, flags })?;
        Ok(fd)
    })
}

pub fn sys_fanotify_init(flags: u32, event_flags: u32) -> SysResult {
    let task = current_task().unwrap();
    let flags = FanotifyFlags::from_bits(flags).ok_or(SysError::EINVAL)?;
    flags.validate()?;
    let allowed = FanotifyFlags::FAN_CLOEXEC | FanotifyFlags::FAN_NONBLOCK | FanotifyFlags::FAN_REPORT_FID;
    if !(flags - allowed).is_empty() {
        return Err(SysError::EINVAL);
    }
    if task.euid() != 0 {
        return Err(SysError::EPERM);
    }
    let event_flags = OpenFlags::from_bits(event_flags as i32).ok_or(SysError::EINVAL)?;
    if !(event_flags - (OpenFlags::O_ACCMODE | OpenFlags::O_NONBLOCK | OpenFlags::O_LARGEFILE)).is_empty()
        || event_flags.access_mode() == OpenFlags::O_ACCMODE
    {
        return Err(SysError::EINVAL);
    }
    let open_flags = if flags.contains(FanotifyFlags::FAN_NONBLOCK) { OpenFlags::O_NONBLOCK } else { OpenFlags::empty() };
    let fd_flags = if flags.contains(FanotifyFlags::FAN_CLOEXEC) { FdFlags::CLOEXEC } else { FdFlags::empty() };
    let group = Arc::new(Group {
        inner: FileInner {
            dentry: TmpDentry::new("", None),
            offset: AtomicUsize::new(0),
            flags: SpinNoIrqLock::new(open_flags),
        },
        event_flags,
        report_fid: flags.contains(FanotifyFlags::FAN_REPORT_FID),
        state: SpinNoIrqLock::new(GroupState { marks: Vec::new(), queue: VecDeque::new(), waiters: Vec::new() }),
    });
    let fd = install_file(group.clone(), fd_flags)?;
    let mut groups = GROUPS.lock();
    groups.retain(|group| group.strong_count() != 0);
    groups.push(Arc::downgrade(&group));
    Ok(fd as isize)
}

pub fn sys_fanotify_mark(fd: usize, flags: u32, mask: u64, dirfd: isize, path: *const u8) -> SysResult {
    const KNOWN: u32 = ADD | REMOVE | DONT_FOLLOW | ONLYDIR | MOUNT | IGNORED_MASK
        | IGNORED_SURV_MODIFY | FLUSH | FILESYSTEM;
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    let group = file.downcast_ref::<Group>().ok_or(SysError::EINVAL)?;
    let cmd = flags & (ADD | REMOVE | FLUSH);
    let kind = flags & (MOUNT | FILESYSTEM);
    if flags & !KNOWN != 0 || !matches!(cmd, ADD | REMOVE | FLUSH)
        || !matches!(kind, 0 | MOUNT | FILESYSTEM)
        || mask & !(EVENTS | EVENT_ON_CHILD | ONDIR) != 0
        || (cmd != FLUSH && mask & EVENTS == 0)
    {
        return Err(SysError::EINVAL);
    }
    if cmd == FLUSH {
        return group.mark(cmd, kind, flags, mask, None);
    }
    let lookup = if flags & DONT_FOLLOW != 0 { AtFlags::AT_SYMLINK_NOFOLLOW } else { AtFlags::empty() };
    let dentry = at_helper(task.clone(), dirfd, path, lookup | AtFlags::AT_EMPTY_PATH)?;
    if dentry.is_negative() {
        return Err(SysError::ENOENT);
    }
    let inode = dentry.inode().ok_or(SysError::ENOENT)?;
    if flags & ONLYDIR != 0 && !inode.inode_type().is_dir() {
        return Err(SysError::ENOTDIR);
    }
    if group.report_fid {
        if kind == MOUNT {
            return Err(SysError::EINVAL);
        }
        FileHandle::of(&dentry)?;
    }
    let subject = match kind {
        MOUNT | FILESYSTEM => {
            let sb = inode.inode_inner().super_block.clone().ok_or(SysError::ENODEV)?;
            if kind == MOUNT { Subject::Mount(sb) } else { Subject::Filesystem(sb) }
        }
        _ => Subject::Inode(Arc::downgrade(&inode)),
    };
    group.mark(cmd, kind, flags, mask, Some(subject))
}

pub fn emit(file: &Arc<dyn File>, event: u64) {
    let mut groups = GROUPS.lock();
    groups.retain(|group| group.strong_count() != 0);
    if groups.is_empty() || file.downcast_ref::<EventFile>().is_some() {
        return;
    }
    let Some(dentry) = file.dentry() else { return; };
    let Some(inode) = dentry.inode() else { return; };
    let subject = Arc::downgrade(&inode);
    let parent = dentry.parent().and_then(|p| p.inode()).map(|p| Arc::downgrade(&p));
    let sb = inode.inode_inner().super_block.as_ref();
    let is_dir = inode.inode_type().is_dir();
    let Some(task) = current_task() else { return; };
    for group in groups.iter().filter_map(Weak::upgrade) {
        group.emit(&subject, parent.as_ref(), sb, event, is_dir, &dentry, task.pid() as i32);
    }
}
