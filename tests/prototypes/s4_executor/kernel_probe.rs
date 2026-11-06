//! Private single-CPU integration probe. Backend errors are SYNTHETIC, not ext4 I/O.
#[cfg(feature = "smp")]
compile_error!("S4 reserved dispatch probe requires the accepted single-CPU profile");
#[path = "s4_recovery_core.rs"]
mod recovery;
#[path = "s4_reserved_wake.rs"]
mod wake;
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use recovery::{Backend, JobId, RecoveryLane, State, Step};
use wake::ReservedWake;

static WAKE: ReservedWake = ReservedWake::new();
static TICKS: AtomicUsize = AtomicUsize::new(0);
static IRQ_WAKES: AtomicUsize = AtomicUsize::new(0);
static IN_IRQ: AtomicBool = AtomicBool::new(false);
static IN_DISPATCH: AtomicBool = AtomicBool::new(false);
static MEASURE: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static INITIATOR_RETURNED: AtomicBool = AtomicBool::new(false);
static RELEASE_BUSY: AtomicBool = AtomicBool::new(false);
static BUSY_POLLS: AtomicUsize = AtomicUsize::new(0);
static BUSY_DISPATCH: AtomicUsize = AtomicUsize::new(0);
static IDLE_DISPATCH: AtomicUsize = AtomicUsize::new(0);
static PASSED: AtomicBool = AtomicBool::new(false);

struct ProbeBackend {
    serial: u64,
    failures: usize,
    attempts: usize,
}
impl Backend for ProbeBackend {
    fn begin(&mut self) -> Step {
        Step::Owned {
            serial: self.serial,
            error: Some(5),
        }
    }
    fn advance(&mut self, serial: u64) -> Step {
        assert!(
            !IN_IRQ.load(Ordering::Relaxed),
            "backend called in timer IRQ"
        );
        assert!(INITIATOR_RETURNED.load(Ordering::Acquire));
        assert_eq!(serial, self.serial);
        self.attempts += 1;
        if self.attempts <= self.failures {
            Step::Owned {
                serial,
                error: Some(5),
            }
        } else {
            Step::Verified
        }
    }
}
struct ProbeRoot {
    lane: RecoveryLane<ProbeBackend, 2>,
    ids: [JobId; 2],
    done: [bool; 2],
}
struct RootCell(UnsafeCell<Option<ProbeRoot>>);
// Only the original executor dispatcher touches the root. IRQ touches WAKE/counters only.
// This overlay refuses SMP and guards accidental dispatcher reentrancy.
unsafe impl Sync for RootCell {}
static ROOT: RootCell = RootCell(UnsafeCell::new(None));

pub fn note_allocation() {
    if MEASURE.load(Ordering::Relaxed) {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
    }
}
pub fn timer_tick() {
    IN_IRQ.store(true, Ordering::Release);
    TICKS.fetch_add(1, Ordering::Relaxed);
    if WAKE.on_tick(crate::timer::get_current_time_ms() as u64) {
        IRQ_WAKES.fetch_add(1, Ordering::Relaxed);
    }
    IN_IRQ.store(false, Ordering::Release);
}
fn arm(root: &ProbeRoot, now: u64) {
    let immediate = root.ids.iter().enumerate().any(|(i, id)| {
        !root.done[i]
            && root
                .lane
                .view(*id)
                .is_some_and(|v| matches!(v.state, State::Ready))
    });
    let deadline = root.lane.next_deadline();
    if immediate || deadline.is_some_and(|t| t <= now) {
        WAKE.ready();
    } else {
        WAKE.arm_deadline(deadline);
    }
}
pub fn install() {
    // These ordinary Runnable allocations happen BEFORE the recovery root starts.
    for _ in 0..32 {
        crate::task::schedule::spawn_kernel_task(async {
            while !RELEASE_BUSY.load(Ordering::Acquire) {
                BUSY_POLLS.fetch_add(1, Ordering::Relaxed);
                crate::utils::yield_now().await;
            }
        });
    }
    crate::task::schedule::spawn_kernel_task(async {
        let now = crate::timer::get_current_time_ms() as u64;
        MEASURE.store(true, Ordering::Relaxed);
        let mut lane = RecoveryLane::try_new(20).unwrap();
        let a = lane
            .reserve(ProbeBackend {
                serial: 1,
                failures: 3,
                attempts: 0,
            })
            .ok()
            .unwrap();
        let b = lane
            .reserve(ProbeBackend {
                serial: 2,
                failures: 12,
                attempts: 0,
            })
            .ok()
            .unwrap();
        lane.start(a, now).unwrap();
        lane.start(b, now).unwrap();
        let root = ProbeRoot {
            lane,
            ids: [a, b],
            done: [false; 2],
        };
        arm(&root, now);
        unsafe {
            *ROOT.0.get() = Some(root);
        }
        MEASURE.store(false, Ordering::Relaxed);
        INITIATOR_RETURNED.store(true, Ordering::Release);
        // This kernel Future now returns; it owns no recovery root or retained handle.
    });
}
pub fn dispatch(ordinary_queue_nonempty: bool) {
    if !WAKE.take_pending() {
        return;
    }
    assert!(!IN_DISPATCH.swap(true, Ordering::AcqRel));
    MEASURE.store(true, Ordering::Relaxed);
    let mut summary = None;
    unsafe {
        if let Some(root) = (&mut *ROOT.0.get()).as_mut() {
            let now = crate::timer::get_current_time_ms() as u64;
            if root.lane.poll_one(now).is_some() {
                if ordinary_queue_nonempty {
                    BUSY_DISPATCH.fetch_add(1, Ordering::Relaxed);
                } else {
                    IDLE_DISPATCH.fetch_add(1, Ordering::Relaxed);
                }
            }
            for i in 0..2 {
                if root.done[i] {
                    continue;
                }
                let view = root.lane.view(root.ids[i]).unwrap();
                if view.state == State::Verified {
                    assert_eq!(view.first_error, Some(5));
                    let backend = root.lane.retire(root.ids[i]).unwrap();
                    assert_eq!(backend.attempts, backend.failures + 1);
                    root.done[i] = true;
                    if i == 0 {
                        RELEASE_BUSY.store(true, Ordering::Release);
                    }
                } else {
                    assert!(root.lane.retire(root.ids[i]).is_none());
                }
            }
            arm(root, now);
            if root.done == [true; 2] {
                summary = Some((root.lane.active(), core::mem::size_of::<ProbeRoot>()));
                *ROOT.0.get() = None;
            }
        }
    }
    MEASURE.store(false, Ordering::Relaxed);
    IN_DISPATCH.store(false, Ordering::Release);
    if let Some((active, bytes)) = summary {
        assert_eq!(active, 0);
        assert_eq!(ALLOCS.load(Ordering::Relaxed), 0);
        assert!(BUSY_DISPATCH.load(Ordering::Relaxed) > 0);
        assert!(IDLE_DISPATCH.load(Ordering::Relaxed) > 0);
        assert!(IRQ_WAKES.load(Ordering::Relaxed) > 0);
        assert!(!PASSED.swap(true, Ordering::Relaxed));
        hal::println!("S4_EXECUTOR_PASS synthetic_backend=1 ticks={} irq_wakes={} busy_dispatch={} idle_dispatch={} ordinary_polls={} allocations=0 root_bytes={} initiator_returned=1",
            TICKS.load(Ordering::Relaxed), IRQ_WAKES.load(Ordering::Relaxed), BUSY_DISPATCH.load(Ordering::Relaxed),
            IDLE_DISPATCH.load(Ordering::Relaxed), BUSY_POLLS.load(Ordering::Relaxed), bytes);
    }
}
