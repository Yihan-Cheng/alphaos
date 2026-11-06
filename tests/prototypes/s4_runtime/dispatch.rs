//! A fixed wake hint driven by the already configured periodic timer.
//! IRQ never accesses RecoveryLane, calls a backend, or queues allocated work.
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub struct ReservedWake {
    deadline: AtomicU64,
    pending: AtomicBool,
}
impl Default for ReservedWake {
    fn default() -> Self {
        Self::new()
    }
}
impl ReservedWake {
    pub const fn new() -> Self {
        Self {
            deadline: AtomicU64::new(u64::MAX),
            pending: AtomicBool::new(false),
        }
    }
    /// Never clears a pending IRQ: an old deadline may cause a harmless extra
    /// dispatch, but cannot authorize early I/O (the lane rechecks its own state).
    pub fn arm_deadline(&self, deadline: Option<u64>) {
        self.deadline
            .store(deadline.unwrap_or(u64::MAX), Ordering::Release);
    }
    pub fn ready(&self) {
        self.arm_deadline(None);
        self.pending.store(true, Ordering::Release);
    }
    pub fn on_tick(&self, now: u64) -> bool {
        let deadline = self.deadline.load(Ordering::Acquire);
        if deadline != u64::MAX && now >= deadline {
            self.pending.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
    pub fn take_pending(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }
}
