//! File access notifications for inode and filesystem marks.
use alloc::{
    boxed::Box,
    collections::VecDeque,
    string::{String, ToString},
    sync::{Arc, Weak},
    vec::Vec,
};
use async_trait::async_trait;
use core::{fmt::Write, future::poll_fn, mem::size_of, sync::atomic::AtomicUsize, task::{Poll, Waker}};

use crate::{
    fs::{file_handle::FileHandle, tmpfs::dentry::TmpDentry, vfs::{file::PollEvents, Dentry, File, FileInner, Inode}, AtFlags, FanotifyFlags, OpenFlags, SuperBlock},
    sync::mutex::SpinNoIrqLock,
    syscall::{at_helper, SysError, SysResult},
    task::{current_task, fs::{FdFlags, FdInfo}},
    utils::get_waker,
};

pub const ACCESS: u64 = 0x01;
pub const MODIFY: u64 = 0x02;
pub const ATTRIB: u64 = 0x04;
pub const CLOSE_WRITE: u64 = 0x08;
pub const CLOSE_NOWRITE: u64 = 0x10;
pub const OPEN: u64 = 0x20;
pub const MOVED_FROM: u64 = 0x40;
pub const MOVED_TO: u64 = 0x80;
pub const CREATE: u64 = 0x100;
pub const DELETE: u64 = 0x200;
pub const DELETE_SELF: u64 = 0x400;
pub const MOVE_SELF: u64 = 0x800;
const OVERFLOW: u64 = 0x4000;
const RENAME: u64 = 0x10000000;
const EVENT_ON_CHILD: u64 = 0x08000000;
const ONDIR: u64 = 0x40000000;
const FILE_EVENTS: u64 = ACCESS | MODIFY | CLOSE_WRITE | CLOSE_NOWRITE | OPEN;
const ENTRY_EVENTS: u64 = CREATE | DELETE | MOVED_FROM | MOVED_TO | RENAME;
const SELF_EVENTS: u64 = DELETE_SELF | MOVE_SELF;
const INODE_EVENTS: u64 = ENTRY_EVENTS | SELF_EVENTS | ATTRIB;
const EVENTS: u64 = FILE_EVENTS | INODE_EVENTS;
const FID: u8 = 1;
const DFID_NAME: u8 = 2;
const DFID: u8 = 3;
const OLD_DFID_NAME: u8 = 10;
const NEW_DFID_NAME: u8 = 12;

const ADD: u32 = 0x001;
const REMOVE: u32 = 0x002;
const DONT_FOLLOW: u32 = 0x004;
const ONLYDIR: u32 = 0x008;
const MOUNT: u32 = 0x010;
const IGNORED_MASK: u32 = 0x020;
const IGNORED_SURV_MODIFY: u32 = 0x040;
const FLUSH: u32 = 0x080;
const FILESYSTEM: u32 = 0x100;
const IGNORE: u32 = 0x400;
const IGNORE_FLAGS: u32 = IGNORED_MASK | IGNORE;
const MAX_EVENTS: usize = 16384;
const MAX_MARKS: usize = 8192;

// Updated while holding GROUPS. A stale true only costs a lock acquisition.
static HAS_GROUPS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static GROUPS: SpinNoIrqLock<Vec<Weak<Group>>> = SpinNoIrqLock::new(Vec::new());

enum Subject {
    Inode(Weak<dyn Inode>),
    Mount(Weak<dyn Dentry>),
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
            Self::Mount(root) => root.strong_count() != 0,
            Self::Filesystem(sb) => sb.strong_count() != 0,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Inode(a), Self::Inode(b)) => a.ptr_eq(b),
            (Self::Mount(a), Self::Mount(b)) => a.ptr_eq(b),
            (Self::Filesystem(a), Self::Filesystem(b)) => a.ptr_eq(b),
            _ => false,
        }
    }
}

struct Mark {
    subject: Subject,
    mask: u64,
    ignore: u64,
    persistent_ignore: bool,
    ignore_with_event_flags: bool,
}

struct Event {
    object: Option<Arc<dyn Dentry>>,
    records: Vec<Record>,
    mask: u64,
    pid: i32,
}

#[derive(PartialEq, Eq)]
struct Record {
    kind: u8,
    handle: FileHandle,
    name: Option<String>,
}

impl Record {
    fn len(&self) -> usize {
        (28 + self.name.as_ref().map_or(0, |name| name.len() + 1)).next_multiple_of(4)
    }

    fn write(&self, output: &mut [u8]) {
        output.fill(0);
        output[0] = self.kind;
        let len = output.len() as u16;
        output[2..4].copy_from_slice(&len.to_ne_bytes());
        output[4..8].copy_from_slice(&self.handle.filesystem_id[0].to_ne_bytes());
        output[8..12].copy_from_slice(&self.handle.filesystem_id[1].to_ne_bytes());
        output[12..28].copy_from_slice(&self.handle.encoded());
        if let Some(name) = &self.name {
            output[28..28 + name.len()].copy_from_slice(name.as_bytes());
        }
    }
}

struct Location<'a> {
    directory: &'a Arc<dyn Dentry>,
    name: &'a str,
}

struct Notification<'a> {
    object: &'a Arc<dyn Dentry>,
    inode: &'a Arc<dyn Inode>,
    location: Option<Location<'a>>,
    destination: Option<Location<'a>>,
    mask: u64,
    pid: i32,
}

fn mount_root(mut dentry: Arc<dyn Dentry>) -> Arc<dyn Dentry> {
    while !dentry.is_mount_root() {
        let Some(parent) = dentry.parent() else { break; };
        dentry = parent;
    }
    dentry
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
    flags: FanotifyFlags,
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
    fn reports_handles(&self) -> bool {
        self.flags.intersects(FanotifyFlags::FAN_REPORT_FID | FanotifyFlags::FAN_REPORT_DIR_FID)
    }

    fn emit(&self, event: &Notification<'_>) {
        let is_dir = event.inode.inode_type().is_dir();
        let dirent = event.mask & ENTRY_EVENTS != 0;
        let self_event = event.mask & SELF_EVENTS != 0;
        let subject = Arc::downgrade(event.inode);
        let parent = event.location.as_ref().and_then(|loc| loc.directory.inode()).map(|inode| Arc::downgrade(&inode));
        let destination = event.destination.as_ref().and_then(|loc| loc.directory.inode()).map(|inode| Arc::downgrade(&inode));
        let sb = event.inode.inode_inner().super_block.as_ref();
        let mut state = self.state.lock();
        let mut mask = 0;
        let mut ignore = 0;
        let mut old_watched = false;
        let mut new_watched = false;
        let mut mount = None;
        state.marks.retain(|mark| mark.subject.alive());
        for mark in &mut state.marks {
            let (matched, old, new) = match &mark.subject {
                Subject::Inode(inode) => {
                    let old = parent.as_ref().is_some_and(|dir| inode.ptr_eq(dir));
                    let new = destination.as_ref().is_some_and(|dir| inode.ptr_eq(dir));
                    let matched = if dirent {
                        old || new
                    } else {
                        inode.ptr_eq(&subject)
                            || (!self_event && (mark.mask | mark.ignore) & EVENT_ON_CHILD != 0 && old)
                    };
                    (matched, old, new)
                }
                Subject::Mount(root) => {
                    let matched = !dirent && !self_event && root.ptr_eq(
                        mount.get_or_insert_with(|| Arc::downgrade(&mount_root(event.object.clone()))),
                    );
                    (matched, false, false)
                }
                Subject::Filesystem(fs) => {
                    let matched = sb.is_some_and(|sb| fs.ptr_eq(sb));
                    (matched, matched, matched)
                }
            };
            if !matched {
                continue;
            }
            if event.mask == MODIFY && !mark.persistent_ignore {
                mark.ignore = 0;
            }
            let selected = mark.mask & event.mask;
            if !is_dir || mark.mask & ONDIR != 0 {
                mask |= selected;
                old_watched |= old && selected != 0;
                new_watched |= new && selected != 0;
            }
            let watched_child = matches!(&mark.subject, Subject::Inode(inode) if old && !dirent && !inode.ptr_eq(&subject));
            if (!mark.ignore_with_event_flags || !is_dir || mark.ignore & ONDIR != 0)
                && (!mark.ignore_with_event_flags || !watched_child || mark.ignore & EVENT_ON_CHILD != 0)
            {
                ignore |= mark.ignore;
            }
        }
        if mask & !ignore == 0 {
            return;
        }

        let records = if self.reports_handles() {
            let Some(records) = self.records(event, old_watched, new_watched) else { return; };
            records
        } else {
            Vec::new()
        };
        let object = (!self.reports_handles()).then(|| event.object.clone());
        let mut mask = mask & !ignore;
        if is_dir && self.reports_handles() {
            mask |= ONDIR;
        }
        if let Some(pending) = state.queue.iter_mut().rev().find(|pending| {
            if pending.pid != event.pid || (pending.mask ^ mask) & ONDIR != 0 {
                return false;
            }
            if let Some(object) = &object {
                return pending.mask == mask && pending.object.as_ref().is_some_and(|old| Arc::ptr_eq(old, object));
            }
            pending.mask & (OVERFLOW | RENAME) == 0 && mask & RENAME == 0 && pending.records == records
        }) {
            pending.mask |= mask;
            return;
        }
        let count = state.queue.len();
        if count < MAX_EVENTS {
            state.queue.push_back(Event { object, records, mask, pid: event.pid });
        } else if count == MAX_EVENTS {
            state.queue.push_back(Event { object: None, records: Vec::new(), mask: OVERFLOW, pid: 0 });
        }
        let waiting = core::mem::take(&mut state.waiters);
        drop(state);
        for waker in waiting {
            waker.wake();
        }
    }

    fn records(&self, event: &Notification<'_>, old_watched: bool, new_watched: bool) -> Option<Vec<Record>> {
        let mut records = Vec::new();
        let child = FileHandle::from_inode(event.inode.as_ref()).ok()?;
        let dirent = event.mask & ENTRY_EVENTS != 0;
        let self_event = event.mask & SELF_EVENTS != 0;
        let dir_fid = self.flags.contains(FanotifyFlags::FAN_REPORT_DIR_FID);
        let named = self.flags.contains(FanotifyFlags::FAN_REPORT_NAME);
        let target = self.flags.contains(FanotifyFlags::FAN_REPORT_TARGET_FID);
        let fid = self.flags.contains(FanotifyFlags::FAN_REPORT_FID);
        let is_dir = event.inode.inode_type().is_dir();
        if event.mask == RENAME {
            for (watched, kind, location) in [
                (old_watched, OLD_DFID_NAME, event.location.as_ref()),
                (new_watched, NEW_DFID_NAME, event.destination.as_ref()),
            ] {
                if let (true, Some(loc)) = (watched, location) {
                    records.push(Record { kind, handle: FileHandle::of(loc.directory).ok()?, name: Some(loc.name.to_string()) });
                }
            }
        } else if dir_fid && !self_event && (dirent || !is_dir) {
            if let Some(loc) = &event.location {
                let kind = if named { DFID_NAME } else { DFID };
                if let Ok(handle) = FileHandle::of(loc.directory) {
                    records.push(Record { kind, handle, name: named.then(|| loc.name.to_string()) });
                }
            }
        } else if dirent && fid {
            let loc = event.location.as_ref()?;
            records.push(Record { kind: FID, handle: FileHandle::of(loc.directory).ok()?, name: None });
        } else if dir_fid && is_dir {
            let kind = if named { DFID_NAME } else { DFID };
            records.push(Record { kind, handle: child, name: named.then(|| ".".to_string()) });
        }
        let report_child = if dirent { target } else { fid && (!is_dir || records.is_empty()) };
        if report_child {
            records.push(Record { kind: FID, handle: child, name: None });
        }
        (!records.is_empty()).then_some(records)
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
            if flags & IGNORE_FLAGS != 0 {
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
            state.marks.push(Mark {
                subject, mask: 0, ignore: 0, persistent_ignore: false, ignore_with_event_flags: false,
            });
            state.marks.last_mut().unwrap()
        } else {
            return Err(SysError::ENOSPC);
        };
        if flags & IGNORE_FLAGS != 0 {
            if flags & IGNORED_MASK != 0 && mark.ignore_with_event_flags {
                return Err(SysError::EEXIST);
            }
            mark.ignore |= mask;
            mark.ignore_with_event_flags |= flags & IGNORE != 0;
            mark.persistent_ignore |= flags & IGNORED_SURV_MODIFY != 0;
        } else {
            mark.mask |= mask;
        }
        Ok(0)
    }

    fn read_event(&self, event: &Event, output: &mut [u8]) -> Result<usize, SysError> {
        let len = size_of::<Metadata>() + event.records.iter().map(Record::len).sum::<usize>();
        if output.len() < len {
            return Err(SysError::EINVAL);
        }

        let fd = if let Some(object) = &event.object {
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
        let mut offset = size_of::<Metadata>();
        for record in &event.records {
            let end = offset + record.len();
            record.write(&mut output[offset..end]);
            offset = end;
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
    let allowed = FanotifyFlags::FAN_CLOEXEC | FanotifyFlags::FAN_NONBLOCK
        | FanotifyFlags::FAN_REPORT_FID | FanotifyFlags::FAN_REPORT_DIR_FID
        | FanotifyFlags::FAN_REPORT_NAME | FanotifyFlags::FAN_REPORT_TARGET_FID;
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
            flags: crate::fs::vfs::file::FileFlags::new(open_flags),
        },
        event_flags,
        flags,
        state: SpinNoIrqLock::new(GroupState { marks: Vec::new(), queue: VecDeque::new(), waiters: Vec::new() }),
    });
    let fd = install_file(group.clone(), fd_flags)?;
    let mut groups = GROUPS.lock();
    groups.retain(|group| group.strong_count() != 0);
    groups.push(Arc::downgrade(&group));
    HAS_GROUPS.store(true, core::sync::atomic::Ordering::Release);
    Ok(fd as isize)
}

pub fn sys_fanotify_mark(fd: usize, flags: u32, mask: u64, dirfd: isize, path: *const u8) -> SysResult {
    const KNOWN: u32 = ADD | REMOVE | DONT_FOLLOW | ONLYDIR | MOUNT | IGNORED_MASK
        | IGNORED_SURV_MODIFY | FLUSH | FILESYSTEM | IGNORE;
    let task = current_task().unwrap();
    let file = task.with_fd_table(|table| table.get_file(fd))?;
    let group = file.downcast_ref::<Group>().ok_or(SysError::EINVAL)?;
    let cmd = flags & (ADD | REMOVE | FLUSH);
    let kind = flags & (MOUNT | FILESYSTEM);
    if flags & !KNOWN != 0 || !matches!(cmd, ADD | REMOVE | FLUSH)
        || !matches!(kind, 0 | MOUNT | FILESYSTEM)
        || mask & !(EVENTS | EVENT_ON_CHILD | ONDIR) != 0
        || (cmd == ADD && mask & EVENTS == 0)
        || flags & IGNORE_FLAGS == IGNORE_FLAGS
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
    if !inode.inode_type().is_dir()
        && (flags & ONLYDIR != 0
            || kind == 0
                && (group.flags.contains(FanotifyFlags::FAN_REPORT_TARGET_FID) || flags & IGNORE != 0)
                && mask & (ENTRY_EVENTS | ONDIR | EVENT_ON_CHILD) != 0)
    {
        return Err(SysError::ENOTDIR);
    }
    if flags & IGNORE != 0 && flags & IGNORED_SURV_MODIFY == 0 {
        if kind != 0 {
            return Err(SysError::EINVAL);
        }
        if inode.inode_type().is_dir() {
            return Err(SysError::EISDIR);
        }
    }
    if kind != 0 && inode.inode_inner().super_block.is_none() {
        return Err(SysError::EINVAL);
    }
    if mask & INODE_EVENTS != 0 && (!group.reports_handles() || kind == MOUNT) {
        return Err(SysError::EINVAL);
    }
    if mask & RENAME != 0 && !group.flags.contains(FanotifyFlags::FAN_REPORT_NAME) {
        return Err(SysError::EINVAL);
    }
    if group.reports_handles() {
        FileHandle::of(&dentry)?;
    }
    let subject = match kind {
        MOUNT => Subject::Mount(Arc::downgrade(&mount_root(dentry))),
        FILESYSTEM => Subject::Filesystem(inode.inode_inner().super_block.clone().ok_or(SysError::ENODEV)?),
        _ => Subject::Inode(Arc::downgrade(&inode)),
    };
    group.mark(cmd, kind, flags, mask, Some(subject))
}

#[inline]
pub fn has_groups() -> bool {
    HAS_GROUPS.load(core::sync::atomic::Ordering::Acquire)
}

pub fn emit(file: &Arc<dyn File>, event: u64) {
    if !HAS_GROUPS.load(core::sync::atomic::Ordering::Acquire)
        || file.downcast_ref::<EventFile>().is_some()
    {
        return;
    }
    let Some(dentry) = file.dentry() else { return; };
    let Ok(inode) = file.inode() else { return; };
    entry(&dentry, &inode, event);
}

pub fn entry(dentry: &Arc<dyn Dentry>, inode: &Arc<dyn Inode>, mask: u64) {
    if !HAS_GROUPS.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut groups = GROUPS.lock();
    groups.retain(|group| group.strong_count() != 0);
    if groups.is_empty() {
        HAS_GROUPS.store(false, core::sync::atomic::Ordering::Release);
        return;
    }
    let Some(task) = current_task() else { return; };
    let (name, directory) = dentry.location();
    let location = directory.as_ref().map(|directory| Location { name: &name, directory });
    let event = Notification { object: dentry, inode, location, destination: None, mask, pid: task.pid() as i32 };
    for group in groups.iter().filter_map(Weak::upgrade) {
        group.emit(&event);
    }
}

pub fn moved(
    object: &Arc<dyn Dentry>,
    inode: &Arc<dyn Inode>,
    source: &(String, Arc<dyn Dentry>),
    destination: &(String, Arc<dyn Dentry>),
) {
    if !HAS_GROUPS.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut groups = GROUPS.lock();
    groups.retain(|group| group.strong_count() != 0);
    if groups.is_empty() {
        HAS_GROUPS.store(false, core::sync::atomic::Ordering::Release);
        return;
    }
    let Some(task) = current_task() else { return; };
    let old = || Location { directory: &source.1, name: &source.0 };
    let new = || Location { directory: &destination.1, name: &destination.0 };
    let pid = task.pid() as i32;
    for group in groups.iter().filter_map(Weak::upgrade) {
        for (mask, location, destination) in [
            (RENAME, Some(old()), Some(new())),
            (MOVED_FROM, Some(old()), None),
            (MOVED_TO, Some(new()), None),
            (MOVE_SELF, None, None),
        ] {
            group.emit(&Notification { object, inode, location, destination, mask, pid });
        }
    }
}

pub fn write_fdinfo(file: &Arc<dyn File>, output: &mut String) {
    let Some(group) = file.downcast_ref::<Group>() else { return; };
    let state = group.state.lock();
    let _ = writeln!(output, "fanotify flags:{:x} event-flags:{:x}", group.flags.bits(), group.event_flags.bits());
    for mark in &state.marks {
        let flags = if mark.persistent_ignore { IGNORED_SURV_MODIFY } else { 0 }
            | if mark.ignore_with_event_flags { IGNORE } else { 0 };
        let mask = mark.mask;
        let ignore = mark.ignore;
        match &mark.subject {
            Subject::Inode(inode) => {
                let Some(inode) = inode.upgrade() else { continue; };
                let inner = inode.inode_inner();
                let device = inner.super_block.as_ref().and_then(Weak::upgrade)
                    .map_or(0, |sb| sb.inner().filesystem_id()[0]);
                let _ = writeln!(output, "fanotify ino:{:x} sdev:{device:x} mflags: {flags:x} mask:{mask:x} ignored_mask:{ignore:x}", inner.ino);
            }
            Subject::Mount(root) => {
                let id = root.upgrade().and_then(|entry| entry.inode())
                    .and_then(|inode| inode.inode_inner().super_block.as_ref()?.upgrade())
                    .map(|sb| sb.inner().filesystem_id()[0]);
                if let Some(id) = id {
                    let _ = writeln!(output, "fanotify mnt_id:{id:x} mflags: {flags:x} mask:{mask:x} ignored_mask:{ignore:x}");
                }
            }
            Subject::Filesystem(fs) => {
                if let Some(sb) = fs.upgrade() {
                    let id = sb.inner().filesystem_id()[0];
                    let _ = writeln!(output, "fanotify sdev:{id:x} mflags: {flags:x} mask:{mask:x} ignored_mask:{ignore:x}");
                }
            }
        }
    }
}
