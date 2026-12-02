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
    task::{manager::TASK_MANAGER, task::{TaskControlBlock, TaskStatus}},
};

enum Node {
    Root,
    Process(Weak<TaskControlBlock>),
    Stat(Arc<dyn Dentry>),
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
            Node::Stat(parent) => Some(parent.clone()),
            _ => self.inner.parent.as_ref().and_then(Weak::upgrade),
        }
    }

    fn open(self: Arc<Self>, flags: OpenFlags) -> Option<Arc<dyn File>> {
        if matches!(self.node, Node::Stat(_)) && flags.intersects(OpenFlags::O_WRONLY | OpenFlags::O_RDWR) {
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
                    node: Node::Stat(self.clone()),
                });
                let content = Arc::new(ProcessStat(task.clone()));
                entry.set_inode(TmpSysInode::new(InodeMode::FILE | InodeMode::from_bits_truncate(0o444), content));
                Some(entry)
            }
            _ => None,
        }
    }

    fn load_child_dentry(self: Arc<Self>) -> Result<Vec<Arc<dyn Dentry>>, SysError> {
        match self.node {
            Node::Stat(_) => Err(SysError::ENOTDIR),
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
