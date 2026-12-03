//! Dynamic task directories and the process identity and state fields of stat.

use alloc::{format, string::String, sync::{Arc, Weak}, vec::Vec};

use crate::{
    fs::{
        tmpfs::{
            dentry::TmpDentry,
            file::TmpFile,
            inode::{EmptyFile, InodeContent, TmpSysInode},
        },
        vfs::{Dentry, DentryInner, File, inode::InodeMode},
        OpenFlags,
    },
    syscall::SysError,
    task::{current_task, fs::FdFlags, manager::TASK_MANAGER, task::{TaskControlBlock, TaskStatus}},
};

enum Node {
    Root,
    Process(Weak<TaskControlBlock>),
    FdInfo(Option<Weak<TaskControlBlock>>, Arc<dyn Dentry>),
    File(Arc<dyn Dentry>),
}

pub struct ProcDentry {
    inner: DentryInner,
    node: Node,
}

impl ProcDentry {
    pub fn root(name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        Arc::new(Self {
            inner: DentryInner::new(name, parent),
            node: Node::Root,
        })
    }

    pub fn fdinfo(parent: Arc<dyn Dentry>, task: Option<Weak<TaskControlBlock>>) -> Arc<dyn Dentry> {
        let entry = Arc::new(Self {
            inner: DentryInner::new("fdinfo", Some(parent.clone())),
            node: Node::FdInfo(task, parent),
        });
        entry.set_inode(TmpSysInode::new(InodeMode::DIR | InodeMode::from_bits_truncate(0o550), Arc::new(EmptyFile)));
        entry
    }
}

impl Dentry for ProcDentry {
    fn dentry_inner(&self) -> &DentryInner {
        &self.inner
    }

    fn new(&self, name: &str, parent: Option<Arc<dyn Dentry>>) -> Arc<dyn Dentry> {
        TmpDentry::new(name, parent)
    }

    fn parent(&self) -> Option<Arc<dyn Dentry>> {
        match &self.node {
            Node::File(parent) | Node::FdInfo(_, parent) => Some(parent.clone()),
            _ => self.inner.parent_dentry(),
        }
    }

    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        if matches!(self.node, Node::File(_)) && flags.intersects(OpenFlags::O_WRONLY | OpenFlags::O_RDWR) {
            return None;
        }
        Some(Arc::new(TmpFile::new(self)))
    }

    fn lookup_uncached_child(self: Arc<Self>, name: &str) -> Option<Arc<dyn Dentry>> {
        match &self.node {
            Node::Root => {
                let tid = name.parse::<usize>().ok()?;
                let task = TASK_MANAGER.get_task(tid)?;
                let entry = Arc::new(Self {
                    inner: DentryInner::new(name, Some(self.clone())),
                    node: Node::Process(Arc::downgrade(&task)),
                });
                entry.set_inode(TmpSysInode::new(InodeMode::DIR | InodeMode::from_bits_truncate(0o555), Arc::new(EmptyFile)));
                Some(entry)
            }
            Node::Process(task) if name == "stat" => {
                task.upgrade()?;
                let entry = Arc::new(Self {
                    inner: DentryInner::new(name, Some(self.clone())),
                    node: Node::File(self.clone()),
                });
                let content = Arc::new(ProcessStat(task.clone()));
                entry.set_inode(TmpSysInode::new(InodeMode::FILE | InodeMode::from_bits_truncate(0o444), content));
                Some(entry)
            }
            Node::Process(task) if name == "fdinfo" => {
                task.upgrade()?;
                Some(Self::fdinfo(self.clone(), Some(task.clone())))
            }
            Node::FdInfo(task, _) => {
                let fd = name.parse().ok()?;
                let caller = current_task()?;
                let task = match task {
                    Some(task) => task.upgrade()?,
                    None => caller.clone(),
                };
                if caller.euid() != 0 && caller.euid() != task.euid() {
                    return None;
                }
                task.with_fd_table(|table| table.get_file(fd)).ok()?;
                let entry = Arc::new(Self {
                    inner: DentryInner::new(name, Some(self.clone())),
                    node: Node::File(self.clone()),
                });
                let content = Arc::new(DescriptorInfo(Arc::downgrade(&task), fd));
                entry.set_inode(TmpSysInode::new(InodeMode::FILE | InodeMode::from_bits_truncate(0o400), content));
                Some(entry)
            }
            _ => None,
        }
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        match self.node {
            Node::File(_) => Err(SysError::ENOTDIR),
            _ => Ok(self.children().into_values().collect()),
        }
    }

    fn new_neg_dentry(self: Arc<Self>, _name: &str) -> Result<Arc<dyn Dentry>, SysError> {
        Err(SysError::ENOENT)
    }
}

struct ProcessStat(Weak<TaskControlBlock>);

impl InodeContent for ProcessStat {
    fn serialize(&self) -> String {
        let Some(task) = self.0.upgrade() else {
            return String::new();
        };
        let state = match task.get_status() {
            TaskStatus::Ready | TaskStatus::Running => 'R',
            TaskStatus::Interruptable => 'S',
            TaskStatus::UnInterruptable => 'D',
            TaskStatus::Zombie => 'Z',
            TaskStatus::Stopped => 'T',
        };
        let comm = task.elf.lock().as_ref().and_then(|file| file.dentry())
            .map_or_else(|| String::from(""), |entry| {
                let name = entry.name();
                let end = (0..=name.len().min(15)).rev().find(|&i| name.is_char_boundary(i)).unwrap_or(0);
                String::from(&name[..end])
            });
        let parent = task.parent().and_then(|p| p.upgrade()).map_or(0, |p| p.pid());
        format!("{} ({}) {} {} {}\n", task.tid(), comm, state, parent, task.pgid())
    }
}

struct DescriptorInfo(Weak<TaskControlBlock>, usize);

impl InodeContent for DescriptorInfo {
    fn serialize(&self) -> String {
        let Some(task) = self.0.upgrade() else { return String::new(); };
        let Ok(descriptor) = task.with_fd_table(|table| table.get_fd_info(self.1)) else {
            return String::new();
        };
        let file = descriptor.file;
        let mut flags = file.flags();
        if descriptor.flags.contains(FdFlags::CLOEXEC) {
            flags |= OpenFlags::O_CLOEXEC;
        }
        let inode = file.inode().ok();
        let number = inode.as_ref().map_or(0, |inode| inode.inode_inner().ino);
        let mount = inode.and_then(|inode| inode.inode_inner().super_block.as_ref()?.upgrade())
            .map_or(0, |sb| sb.inner().filesystem_id()[0]);
        let mut output = format!("pos:\t{}\nflags:\t0{:o}\nmnt_id:\t{}\nino:\t{}\n", file.pos(), flags.bits(), mount, number);
        crate::fs::fanotify::write_fdinfo(&file, &mut output);
        output
    }
}
