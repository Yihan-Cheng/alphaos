#![feature(must_not_suspend)]
extern crate s4_runtime;
use s4_runtime::{Budget, Error, Event, Prepared, Runtime};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::{Context, Poll, Wake, Waker},
};

// Per-test-thread allocator failure/counting, independent of test-harness allocations.
thread_local! {
    static FAIL_AFTER: Cell<isize> = const { Cell::new(-1) };
    static ALLOCS: Cell<usize> = const { Cell::new(0) };
}
struct CheckedAllocator;
unsafe impl GlobalAlloc for CheckedAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.with(|c| c.set(c.get() + 1));
        let fail = FAIL_AFTER.with(|c| match c.get() {
            -1 => false,
            0 => true,
            n => {
                c.set(n - 1);
                false
            }
        });
        if fail {
            std::ptr::null_mut()
        } else {
            System.alloc(layout)
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        System.dealloc(p, layout);
    }
}
#[global_allocator]
static ALLOCATOR: CheckedAllocator = CheckedAllocator;
struct Counter(AtomicUsize);
impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
fn counted_waker() -> (Arc<Counter>, Waker) {
    let counter = Arc::new(Counter(AtomicUsize::new(0)));
    (counter.clone(), Waker::from(counter))
}
fn poll<F: Future>(f: Pin<&mut F>, waker: &Waker) -> Poll<F::Output> {
    f.poll(&mut Context::from_waker(waker))
}
fn allocations() -> usize {
    ALLOCS.with(Cell::get)
}

#[test]
fn early_notification_before_registration_is_retained() {
    let event = Event::<2>::try_new().unwrap();
    let epoch = event.epoch();
    event.notify().unwrap();
    let mut wait = event.listen(epoch).unwrap();
    let (_, waker) = counted_waker();
    assert_eq!(poll(Pin::new(&mut wait), &waker), Poll::Ready(Ok(())));
    assert_eq!(event.live_waiters(), 0);
}
#[test]
fn registered_waiter_is_woken_and_cancelled_slot_is_reused_safely() {
    let event = Event::<1>::try_new().unwrap();
    let mut wait = event.listen(event.epoch()).unwrap();
    assert!(matches!(event.listen(event.epoch()), Err(Error::Capacity)));
    let (counter, waker) = counted_waker();
    assert!(poll(Pin::new(&mut wait), &waker).is_pending());
    drop(wait);
    assert_eq!(event.live_waiters(), 0);
    let mut next = event.listen(event.epoch()).unwrap();
    assert!(poll(Pin::new(&mut next), &waker).is_pending());
    event.notify().unwrap();
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(poll(Pin::new(&mut next), &waker), Poll::Ready(Ok(())));
}
#[test]
fn replacing_waker_preserves_only_current_task_registration() {
    let event = Event::<1>::try_new().unwrap();
    let mut wait = event.listen(event.epoch()).unwrap();
    let (old, old_waker) = counted_waker();
    let (new, new_waker) = counted_waker();
    assert!(poll(Pin::new(&mut wait), &old_waker).is_pending());
    assert!(poll(Pin::new(&mut wait), &new_waker).is_pending());
    event.notify().unwrap();
    assert_eq!(old.0.load(Ordering::Relaxed), 0);
    assert_eq!(new.0.load(Ordering::Relaxed), 1);
}
#[test]
fn wake_callback_can_reenter_event_without_holding_its_lock() {
    struct Reenter(Arc<Event<1>>, AtomicUsize);
    impl Wake for Reenter {
        fn wake(self: Arc<Self>) {
            self.1.store(self.0.epoch() as usize, Ordering::Relaxed);
        }
    }
    let event = Event::<1>::try_new().unwrap();
    let counter = Arc::new(Reenter(event.clone(), AtomicUsize::new(0)));
    let waker = Waker::from(counter.clone());
    let mut wait = event.listen(event.epoch()).unwrap();
    assert!(poll(Pin::new(&mut wait), &waker).is_pending());
    event.notify().unwrap();
    assert_eq!(counter.1.load(Ordering::Relaxed), 1);
}
#[test]
fn notification_races_with_poll_without_lost_wakeup() {
    let (_, waker) = counted_waker();
    for _ in 0..300 {
        let event = Event::<1>::try_new().unwrap();
        let mut wait = event.listen(event.epoch()).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| event.notify().unwrap());
            let _ = poll(Pin::new(&mut wait), &waker);
        });
        // Future may already have completed on its first poll; if slot remains, it must finish now.
        if event.live_waiters() != 0 {
            assert_eq!(poll(Pin::new(&mut wait), &waker), Poll::Ready(Ok(())));
        }
    }
}
#[test]
fn budget_reservation_is_atomic_and_checked_for_overflow() {
    let budget = Budget::try_new([4, 2, usize::MAX]).unwrap();
    let credit = budget.reserve([2, 1, usize::MAX]).unwrap();
    assert!(matches!(budget.reserve([1, 2, 0]), Err(Error::Capacity)));
    assert_eq!(budget.usage().0, [2, 1, usize::MAX]);
    assert!(matches!(budget.reserve([0, 0, 1]), Err(Error::Overflow)));
    drop(credit);
    assert_eq!(budget.usage(), ([0, 0, 0], [2, 1, usize::MAX]));
}
struct DropCount(Arc<AtomicUsize>);
impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
type Root = Runtime<DropCount, 2, 2, 4>;
#[test]
fn cancellation_after_submit_keeps_resources_until_completion() {
    let budget = Budget::try_new([2, 8192]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let root = Root::try_new().unwrap();
    let prepared = Prepared::try_new(
        DropCount(dropped.clone()),
        budget.reserve([1, 4096]).unwrap(),
    )
    .unwrap();
    let observation = root.submit(prepared).ok().unwrap();
    let id = observation.id();
    drop(observation);
    assert_eq!(root.active(), 1);
    assert_eq!(budget.usage().0, [1, 4096]);
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    root.complete(id, Ok(())).unwrap();
    assert_eq!(root.active(), 0);
    assert_eq!(budget.usage().0, [0, 0]);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
    assert_eq!(root.complete(id, Ok(())), Err(Error::Stale));
}
#[test]
fn pre_submission_cancellation_and_root_capacity_rollback() {
    let budget = Budget::try_new([4, 16384]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let root = Root::try_new().unwrap();
    let prepare = || {
        Prepared::try_new(
            DropCount(dropped.clone()),
            budget.reserve([1, 4096]).unwrap(),
        )
        .unwrap()
    };
    drop(prepare());
    assert_eq!(budget.usage().0, [0, 0]);
    let a = root.submit(prepare()).ok().unwrap();
    let b = root.submit(prepare()).ok().unwrap();
    let (error, rejected) = root.submit(prepare()).err().unwrap();
    assert_eq!(error, Error::Capacity);
    drop(rejected);
    assert_eq!(budget.usage().0, [2, 8192]);
    root.complete(a.id(), Ok(())).unwrap();
    root.complete(b.id(), Ok(())).unwrap();
    assert_eq!(dropped.load(Ordering::Relaxed), 4);
}
#[test]
fn independent_observers_keep_error_and_completion_performs_no_allocation() {
    let budget = Budget::try_new([2, 8192]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let root = Root::try_new().unwrap();
    let prepared =
        Prepared::try_new(DropCount(dropped), budget.reserve([1, 4096]).unwrap()).unwrap();
    let a = root.submit(prepared).ok().unwrap();
    let b = a.clone();
    let (_, waker) = counted_waker();
    let mut wa = std::pin::pin!(a.wait());
    let mut wb = std::pin::pin!(b.wait());
    assert!(poll(wa.as_mut(), &waker).is_pending());
    assert!(poll(wb.as_mut(), &waker).is_pending());
    let before = allocations();
    root.complete(a.id(), Err(Error::Io)).unwrap();
    assert_eq!(allocations(), before);
    assert_eq!(poll(wa.as_mut(), &waker), Poll::Ready(Err(Error::Io)));
    assert_eq!(poll(wb.as_mut(), &waker), Poll::Ready(Err(Error::Io)));
    assert_eq!(a.result(), Some(Err(Error::Io)));
    assert_eq!(b.result(), Some(Err(Error::Io)));
    assert_eq!(budget.usage().0, [0, 0]);
}
#[test]
fn actual_arc_allocation_failures_rollback_each_preparation_step() {
    let budget = Budget::try_new([2, 8192]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    // Prepared allocates Event then Operation: fail each allocator call, not a fake quota failure.
    for fail_after in [0, 1] {
        let credit = budget.reserve([1, 4096]).unwrap();
        let payload = DropCount(dropped.clone());
        FAIL_AFTER.with(|v| v.set(fail_after));
        let result: Result<Prepared<_, 2, 4>, _> = Prepared::try_new(payload, credit);
        FAIL_AFTER.with(|v| v.set(-1));
        assert!(matches!(result, Err(Error::NoMemory)));
        assert_eq!(budget.usage().0, [0, 0]);
    }
    assert_eq!(dropped.load(Ordering::Relaxed), 2);
}
#[test]
fn second_operation_completion_cannot_be_confused_with_retired_slot() {
    let budget = Budget::try_new([2, 8192]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let root = Root::try_new().unwrap();
    let prepare = || {
        Prepared::try_new(
            DropCount(dropped.clone()),
            budget.reserve([1, 4096]).unwrap(),
        )
        .unwrap()
    };
    let old = root.submit(prepare()).ok().unwrap();
    root.complete(old.id(), Ok(())).unwrap();
    let new = root.submit(prepare()).ok().unwrap();
    assert_ne!(old.id(), new.id());
    assert_eq!(root.complete(old.id(), Err(Error::Io)), Err(Error::Stale));
    assert_eq!(new.result(), None);
    root.complete(new.id(), Ok(())).unwrap();
}

#[test]
fn operation_id_from_another_runtime_cannot_complete_local_operation() {
    let budget = Budget::try_new([2, 8192]).unwrap();
    let dropped = Arc::new(AtomicUsize::new(0));
    let a = Root::try_new().unwrap();
    let b = Root::try_new().unwrap();
    let prepare = || {
        Prepared::try_new(
            DropCount(dropped.clone()),
            budget.reserve([1, 4096]).unwrap(),
        )
        .unwrap()
    };
    let first = a.submit(prepare()).ok().unwrap();
    let second = b.submit(prepare()).ok().unwrap();
    assert_ne!(first.id(), second.id());
    assert_eq!(b.complete(first.id(), Ok(())), Err(Error::Stale));
    assert_eq!(second.result(), None);
    a.complete(first.id(), Ok(())).unwrap();
    b.complete(second.id(), Ok(())).unwrap();
}

#[test]
fn completion_retains_root_capacity_during_reentrant_payload_cleanup() {
    struct Probe(Box<dyn Fn()>);
    impl Drop for Probe {
        fn drop(&mut self) {
            (self.0)();
        }
    }
    type ProbeRoot = Runtime<Probe, 1, 1, 1>;
    let root = Arc::new(ProbeRoot::try_new().unwrap());
    let weak = Arc::downgrade(&root);
    let budget = Budget::try_new([1]).unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let counter = observed.clone();
    let payload = Probe(Box::new(move || {
        // This reenters the runtime and would deadlock if cleanup ran under its short lock.
        let root = weak.upgrade().unwrap();
        counter.store(root.active(), Ordering::Relaxed);
    }));
    let prepared = Prepared::try_new(payload, budget.reserve([1]).unwrap()).unwrap();
    let observation = root.submit(prepared).ok().unwrap();
    root.complete(observation.id(), Ok(())).unwrap();
    assert_eq!(observed.load(Ordering::Relaxed), 1);
    assert_eq!(root.active(), 0);
    assert_eq!(budget.usage().0, [0]);
}

#[path = "page_range_tests.rs"]
mod page_range_tests;

#[test]
fn reserved_timer_hint_keeps_irq_across_rearm_without_allocation() {
    let hint = s4_runtime::dispatch::ReservedWake::new();
    let before = allocations();
    hint.arm_deadline(Some(20));
    assert!(!hint.on_tick(19));
    assert!(!hint.take_pending());
    assert!(hint.on_tick(20));
    hint.arm_deadline(Some(40)); // never clear an IRQ that preceded this rearm
    assert!(hint.take_pending());
    assert!(!hint.on_tick(39));
    assert!(hint.on_tick(40));
    assert!(hint.take_pending());
    hint.ready();
    assert!(hint.take_pending());
    assert!(!hint.on_tick(u64::MAX)); // disarmed sentinel is never a timer
    assert_eq!(allocations(), before);
}

#[test]
fn reserved_timer_signal_during_dispatch_is_not_lost() {
    let hint = Arc::new(s4_runtime::dispatch::ReservedWake::new());
    hint.ready();
    assert!(hint.take_pending());
    hint.arm_deadline(Some(5));
    let other = hint.clone();
    std::thread::spawn(move || { assert!(other.on_tick(5)); }).join().unwrap();
    hint.arm_deadline(Some(10)); // publishing the next deadline must preserve the wake
    assert!(hint.take_pending());
    assert!(!hint.take_pending());
}
