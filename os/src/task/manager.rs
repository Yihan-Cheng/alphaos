// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use alloc::{collections::btree_map::BTreeMap, sync::{Arc, Weak}, vec::Vec};
use log::info;

use crate::sync::mutex::SpinNoIrqLock;

use super::{task::TaskControlBlock, tid::{PGid, Tid}, INITPROC_PID};

// TIDs start at 1, grow monotonically and are recycled on final TCB
// destruction. Keep at most one page of direct slots on the two 64-bit
// targets. IDs outside this range retain the ordered tree fallback.
// The direct slots are initialized statically and never need to grow
// under the task-table lock.
pub(crate) const DIRECT_TIDS: usize = 512;

struct TaskTable {
    slots: [Option<Arc<TaskControlBlock>>; DIRECT_TIDS],
    // Upper bound for snapshots, so small groups do not scan a page.
    end: usize,
    used: usize,
    overflow: BTreeMap<Tid, Arc<TaskControlBlock>>,
}

impl TaskTable {
    #[inline]
    fn len(&self) -> usize {
        self.used + self.overflow.len()
    }

    #[inline]
    fn insert(&mut self, task: Arc<TaskControlBlock>) -> Option<Arc<TaskControlBlock>> {
        let tid = task.tid();
        let Some(slot) = self.slots.get_mut(tid) else {
            return self.overflow.insert(tid, task);
        };
        self.end = self.end.max(tid + 1);
        let previous = slot.replace(task);
        self.used += usize::from(previous.is_none());
        previous
    }

    #[inline]
    fn remove(&mut self, tid: Tid) -> Option<Arc<TaskControlBlock>> {
        if let Some(slot) = self.slots.get_mut(tid) {
            let task = slot.take()?;
            self.used -= 1;
            Some(task)
        } else {
            self.overflow.remove(&tid)
        }
    }

    #[inline]
    fn get(&self, tid: Tid) -> Option<&Arc<TaskControlBlock>> {
        match self.slots.get(tid) {
            Some(slot) => slot.as_ref(),
            None => self.overflow.get(&tid),
        }
    }

    fn snapshot(&self) -> Vec<Arc<TaskControlBlock>> {
        let mut out = Vec::with_capacity(self.len());
        out.extend(self.slots[..self.end].iter().flatten().cloned());
        out.extend(self.overflow.values().cloned());
        out
    }
}

/// Task manager to manage all tasks in the system.
pub struct TaskManager(SpinNoIrqLock<TaskTable>);
impl TaskManager {
    /// Create a new task manager.
    pub const fn new() -> Self {
        Self(SpinNoIrqLock::new(TaskTable {
            slots: [const { None }; DIRECT_TIDS],
            end: 0,
            used: 0,
            overflow: BTreeMap::new(),
        }))
    }
    /// Publish a strong reference until the normal exit or reap path.
    pub fn add_task(&self, task: &Arc<TaskControlBlock>) {
        let previous = self.0.lock().insert(task.clone());
        drop(previous);
    }
    /// The init task cannot be removed.
    pub fn has_task_except_initproc(&self) -> bool {
        self.0.lock().len() > 1
    }
    /// Release the manager's reference outside its IRQ-disabled lock.
    pub fn remove_task(&self, tid: Tid) {
        assert!(tid != INITPROC_PID);
        let removed = self.0.lock().remove(tid);
        drop(removed);
    }
    /// Get the task by tid.
    pub fn get_task(&self, tid: Tid) -> Option<Arc<TaskControlBlock>> {
        self.0.lock().get(tid).cloned()
    }
    /// Get the init task.
    pub fn get_init_proc(&self) -> Arc<TaskControlBlock> {
        self.get_task(INITPROC_PID).unwrap()
    }
    /// Take an ordered snapshot, allowing callbacks to reenter the manager.
    pub fn tasks_group(&self) -> Vec<Arc<TaskControlBlock>> {
        self.0.lock().snapshot()
    }
    /// Do something for each task.
    pub fn for_each_task<F: FnMut(&Arc<TaskControlBlock>)>(&self, mut f: F) {
        for task in self.tasks_group() {
            f(&task)
        }
    }
}
/// Group of tasks with the same process group id doing some work together.
pub struct ProcessGroupManager (SpinNoIrqLock<BTreeMap<PGid, Vec<Weak<TaskControlBlock>>>>);

impl ProcessGroupManager {
    /// Create a new `ProcessGroupManager`
    pub const fn new() -> Self {
        Self(SpinNoIrqLock::new(BTreeMap::new()))
    }
    /// initiate a group by group leader
    pub fn add_group(&self, group_leader: &Arc<TaskControlBlock>) {
        info!("add group with leader {}, now pgid is {}" , group_leader.tid(), group_leader.pgid());
        let pgid = group_leader.tid();
        group_leader.set_pgid(pgid);
        info!("add group with leader {}, now pgid is {}" , group_leader.tid(), group_leader.pgid());
        let mut group = Vec::new();
        group.push(Arc::downgrade(group_leader));
        self.0.lock().insert(pgid, group); 
        info!("insert group {} with leader {}" , pgid, group_leader.tid());
    }
    /// add a task to a group
    pub fn add_task_to_group(&self,pgid: PGid, task: &Arc<TaskControlBlock>) {
        //info!("add task {} to group {}, processor id {}", task.tid(), pgid, current_processor().id() );
        task.set_pgid(pgid);
        self.0.lock().get_mut(&pgid).unwrap()
        .push(Arc::downgrade(task));
    }
    /// Publishing a detached leader inherits its already initialized
    /// pgid. No extra lock round trip is needed to write the same pgid.
    pub(crate) fn inherit_group(&self, child: &Arc<TaskControlBlock>) {
        let pgid = child.pgid();
        self.0.lock().get_mut(&pgid).unwrap().push(Arc::downgrade(child));
    }

    /// Membership checks need no allocation or per-member Weak clones.
    pub(crate) fn has_group(&self, pgid: PGid) -> bool {
        self.0.lock().contains_key(&pgid)
    }

    /// get a group by pgid
    pub fn get_group(&self, pgid: PGid) -> Option<Vec<Weak<TaskControlBlock>>> {
        self.0.lock().get(&pgid).cloned()
    }
    /// remove a task from a group
    pub fn remove(&self, task: &Arc<TaskControlBlock>) {
        //info!("remove task {} from group {}", task.tid(), task.pgid());
        if let Some(group) = self.0.lock().get_mut(&task.pgid()) {
            // A Weak keeps the allocation address stable. Checking the
            // count alone suffices for pruning, without upgrading every
            // surviving member just to compare identities.
            let ptr = Arc::as_ptr(task);
            group.retain(|t| t.as_ptr() != ptr && t.strong_count() != 0);
        }
    }
}
/// The global task manager
pub static TASK_MANAGER: TaskManager = TaskManager::new();
/// The global process group manager
pub static PROCESS_GROUP_MANAGER: ProcessGroupManager = ProcessGroupManager::new();