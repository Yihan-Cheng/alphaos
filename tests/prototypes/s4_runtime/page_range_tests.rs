use super::{allocations, counted_waker, poll, FAIL_AFTER};
use s4_runtime::{
    page::{PageRuntime, PageTracker, SnapshotReservation, TargetStatus},
    range::{ByteRange, RangeGate, RangePermit},
    Budget, Error,
};
use std::{sync::Arc, task::Poll};
type Gate = RangeGate<8, 4>;
type Permit = RangePermit<8, 4>;
type Page = PageTracker<8, 4>;
type Root = PageRuntime<8, 4, 4, 2>;
fn all(gate: &Arc<Gate>, children: usize) -> Permit {
    gate.try_acquire(ByteRange::new(0, gate.view().0).unwrap(), children)
        .unwrap()
}
fn fixture(eof: u64, offset: u64) -> (Arc<Gate>, Arc<Page>) {
    let gate = Gate::try_new(eof).unwrap();
    let permit = all(&gate, 0);
    let page = Page::try_new(&permit, offset).unwrap();
    drop(permit);
    (gate, page)
}
#[test]
fn truncate_blocks_newcomers_but_allows_only_finite_preaccepted_children() {
    let gate = Gate::try_new(8192).unwrap();
    let mut parent = all(&gate, 2);
    let mut change = gate.queue_change(17).unwrap();
    assert!(matches!(
        gate.try_acquire(ByteRange::new(0, 4096).unwrap(), 0),
        Err(Error::Busy)
    ));
    let mut a = parent.derive(ByteRange::new(0, 4096).unwrap()).unwrap();
    let b = parent.derive(ByteRange::new(4096, 4096).unwrap()).unwrap();
    assert!(matches!(
        parent.derive(ByteRange::new(0, 4096).unwrap()),
        Err(Error::Capacity)
    ));
    assert!(matches!(
        a.derive(ByteRange::new(0, 4096).unwrap()),
        Err(Error::Capacity)
    ));
    assert!(change.try_activate().unwrap().is_none());
    drop(parent);
    drop(a);
    assert!(change.try_activate().unwrap().is_none());
    drop(b);
    change.try_activate().unwrap().unwrap().commit().unwrap();
    assert_eq!(gate.view(), (17, 1, 0, 0, false));
}
#[test]
fn queued_changes_are_fifo_and_head_cancellation_unblocks_next() {
    let gate = Gate::try_new(8192).unwrap();
    let first = gate.queue_change(100).unwrap();
    let mut second = gate.queue_change(200).unwrap();
    assert!(second.try_activate().unwrap().is_none());
    drop(first);
    second.try_activate().unwrap().unwrap().commit().unwrap();
    assert_eq!(gate.view().0, 200);
}
#[test]
fn change_queue_is_bounded_and_cancellation_returns_capacity() {
    let gate = RangeGate::<1, 1>::try_new(8192).unwrap();
    let request = gate.queue_change(100).unwrap();
    assert!(matches!(gate.queue_change(200), Err(Error::Capacity)));
    drop(request);
    assert!(gate.queue_change(200).is_ok());
}
#[test]
fn cancelling_an_async_change_removes_both_queue_and_wait_registration() {
    let gate = Gate::try_new(8192).unwrap();
    let permit = all(&gate, 0);
    let mut change = Box::pin(gate.queue_change(10).unwrap().acquire());
    let (_, waker) = counted_waker();
    assert!(poll(change.as_mut(), &waker).is_pending());
    assert_eq!(gate.view().3, 1);
    drop(change);
    assert_eq!(gate.view().3, 0);
    assert!(gate
        .try_acquire(ByteRange::new(0, 8192).unwrap(), 0)
        .is_ok());
    drop(permit);
}
#[test]
fn exclusive_cancel_keeps_eof_but_uncertain_backend_failure_poison_stops_access() {
    let gate = Gate::try_new(8192).unwrap();
    let mut change = gate.queue_change(10).unwrap();
    let exclusive = change.try_activate().unwrap().unwrap();
    assert!(matches!(
        gate.try_acquire(ByteRange::new(0, 1).unwrap(), 0),
        Err(Error::Busy)
    ));
    drop(exclusive);
    assert_eq!(gate.view(), (8192, 0, 0, 0, false));
    let mut change = gate.queue_change(10).unwrap();
    change.try_activate().unwrap().unwrap().fail_uncertain();
    assert!(matches!(
        gate.try_acquire(ByteRange::new(0, 1).unwrap(), 0),
        Err(Error::Io)
    ));
    assert!(matches!(gate.queue_change(100), Err(Error::Io)));
}
#[test]
fn range_rejects_invalid_overflow_and_child_range_escape() {
    assert_eq!(ByteRange::new(u64::MAX, 1), Err(Error::Overflow));
    let gate = Gate::try_new(8192).unwrap();
    assert!(matches!(
        gate.try_acquire(ByteRange { start: 5, end: 4 }, 0),
        Err(Error::Invalid)
    ));
    let mut permit = gate
        .try_acquire(ByteRange::new(0, 4096).unwrap(), 1)
        .unwrap();
    assert!(matches!(
        permit.derive(ByteRange::new(4096, 4096).unwrap()),
        Err(Error::Invalid)
    ));
    assert!(permit.derive(ByteRange::new(0, 4096).unwrap()).is_ok());
}
#[test]
fn shared_operations_do_not_serialize_independent_pages() {
    let (gate, first) = fixture(8192, 0);
    let create = all(&gate, 0);
    let second = Page::try_new(&create, 4096).unwrap();
    drop(create);
    let a = all(&gate, 0);
    let b = all(&gate, 0);
    first.notice_write(&a).unwrap();
    second.notice_write(&b).unwrap();
    let closed = first
        .try_close(a, SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap();
    assert_eq!(first.notice_write(&b), Err(Error::Busy));
    assert!(second.notice_write(&b).is_ok());
    drop(closed);
}
#[test]
fn copy_gate_cancellation_keeps_dirty_and_snapshot_clips_to_eof() {
    let (gate, page) = fixture(8197, 8192);
    let permit = all(&gate, 0);
    assert_eq!(page.notice_write(&permit), Ok(1));
    assert_eq!(page.notice_write(&permit), Ok(1));
    let closed = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap();
    assert_eq!(page.notice_write(&permit), Err(Error::Busy));
    drop(closed);
    assert!(page.view().pending && !page.view().closed && !page.view().inflight);
    let work = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    assert_eq!(
        work.bytes(),
        ByteRange {
            start: 8192,
            end: 8197
        }
    );
    drop(work); // unsubmitted cancellation restores a pending retry obligation
    assert!(page.view().pending && !page.view().inflight);
}
#[test]
fn no_pending_dirty_still_captures_and_waits_for_entry_writeback() {
    let (gate, page) = fixture(8192, 0);
    let budget = Budget::try_new([4, 16384]).unwrap();
    let runtime = Root::try_new().unwrap();
    page.notice_write(&all(&gate, 0)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    assert!(!page.view().pending && page.view().inflight);
    let target = page.capture(all(&gate, 0)).unwrap();
    assert_eq!(target.status(), TargetStatus::Waiting);
    let observation = runtime.submit(submission, work).unwrap();
    let (_, waker) = counted_waker();
    let mut wait = Box::pin(target.wait_entry());
    assert!(poll(wait.as_mut(), &waker).is_pending());
    let before = allocations();
    runtime.complete(observation.id(), Ok(())).unwrap();
    assert_eq!(allocations(), before);
    assert_eq!(poll(wait.as_mut(), &waker), Poll::Ready(Ok(())));
    assert_eq!(target.status(), TargetStatus::Covered);
    assert_eq!(observation.result(), Some(Ok(())));
}
#[test]
fn redirty_during_writeback_keeps_new_generation_and_fixed_sync_target_terminates() {
    let (gate, page) = fixture(8192, 0);
    let budget = Budget::try_new([4, 16384]).unwrap();
    let runtime = Root::try_new().unwrap();
    page.notice_write(&all(&gate, 0)).unwrap();
    let mut first = page.capture(all(&gate, 1)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(
            first.snapshot_permit().unwrap(),
            SnapshotReservation::try_new().unwrap(),
        )
        .ok()
        .unwrap()
        .seal_metadata();
    first.associate(&work).unwrap();
    let one = runtime.submit(submission, work).unwrap();
    assert_eq!(page.notice_write(&all(&gate, 0)), Ok(2));
    let mut second = page.capture(all(&gate, 1)).unwrap();
    assert_eq!(second.status(), TargetStatus::Waiting);
    runtime.complete(one.id(), Ok(())).unwrap();
    assert_eq!(first.status(), TargetStatus::Covered);
    assert_eq!(second.status(), TargetStatus::NeedsSnapshot);
    assert_eq!(page.view().written, 1);
    assert!(page.view().pending);
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(
            second.snapshot_permit().unwrap(),
            SnapshotReservation::try_new().unwrap(),
        )
        .ok()
        .unwrap()
        .seal_metadata();
    second.associate(&work).unwrap();
    let two = runtime.submit(submission, work).unwrap();
    assert_eq!(page.notice_write(&all(&gate, 0)), Ok(3));
    runtime.complete(two.id(), Ok(())).unwrap();
    assert_eq!(second.generation(), 2);
    assert_eq!(second.status(), TargetStatus::Covered);
    assert_eq!(page.view().modified, 3);
    assert_eq!(page.view().written, 2);
    assert!(page.view().pending);
}
#[test]
fn failed_round_is_seen_independently_and_a_later_sync_can_retry() {
    let (gate, page) = fixture(8192, 0);
    let budget = Budget::try_new([4, 16384]).unwrap();
    let runtime = Root::try_new().unwrap();
    page.notice_write(&all(&gate, 0)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    let a = page.capture(all(&gate, 0)).unwrap();
    let b = page.capture(all(&gate, 0)).unwrap();
    let io = runtime.submit(submission, work).unwrap();
    runtime.complete(io.id(), Err(Error::Io)).unwrap();
    assert_eq!(a.status(), TargetStatus::Failed(Error::Io));
    drop(a);
    assert_eq!(b.status(), TargetStatus::Failed(Error::Io));
    assert!(page.view().pending);
    let mut retry = page.capture(all(&gate, 1)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(
            retry.snapshot_permit().unwrap(),
            SnapshotReservation::try_new().unwrap(),
        )
        .ok()
        .unwrap()
        .seal_metadata();
    retry.associate(&work).unwrap();
    let io = runtime.submit(submission, work).unwrap();
    runtime.complete(io.id(), Ok(())).unwrap();
    assert_eq!(retry.status(), TargetStatus::Covered);
    assert_eq!(b.status(), TargetStatus::Failed(Error::Io));
    assert!(!page.view().pending);
}
#[test]
fn single_page_cannot_start_second_writeback_before_first_completes() {
    let (gate, page) = fixture(8192, 0);
    page.notice_write(&all(&gate, 0)).unwrap();
    let work = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    page.notice_write(&all(&gate, 0)).unwrap();
    let second = page.try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap());
    assert!(matches!(second, Err((Error::Busy, _, _))));
    drop(second);
    drop(work);
    assert!(page.view().pending);
}
#[test]
fn submitted_writeback_retains_range_and_quota_after_observer_cancels() {
    let (gate, page) = fixture(8192, 0);
    let budget = Budget::try_new([4, 16384]).unwrap();
    let runtime = Root::try_new().unwrap();
    page.notice_write(&all(&gate, 0)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = page
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    let io = runtime.submit(submission, work).unwrap();
    let id = io.id();
    drop(io);
    let mut truncate = gate.queue_change(0).unwrap();
    assert!(truncate.try_activate().unwrap().is_none());
    assert_eq!(runtime.active(), 1);
    assert_eq!(budget.usage().0, [1, 4096]);
    runtime.complete(id, Ok(())).unwrap();
    assert_eq!(budget.usage().0, [0, 0]);
    truncate.try_activate().unwrap().unwrap().commit().unwrap();
    assert_eq!(gate.view().0, 0);
}
#[test]
fn old_page_metadata_rejected_after_shrink_and_reextend_even_at_same_offset() {
    let (gate, page) = fixture(8192, 0);
    for eof in [0, 8192] {
        let mut request = gate.queue_change(eof).unwrap();
        request.try_activate().unwrap().unwrap().commit().unwrap();
    }
    let fresh = all(&gate, 0);
    assert_eq!(page.notice_write(&fresh), Err(Error::Stale));
    assert!(matches!(page.capture(fresh), Err(Error::Stale)));
    let other = Gate::try_new(8192).unwrap();
    let unrelated = all(&other, 0);
    assert_eq!(page.notice_write(&unrelated), Err(Error::Invalid));
}
#[test]
fn snapshot_and_range_real_allocation_failures_leave_state_and_permits_balanced() {
    let (gate, page) = fixture(8192, 0);
    for failure in [0, 1] {
        FAIL_AFTER.with(|v| v.set(failure));
        let result = SnapshotReservation::<8>::try_new();
        FAIL_AFTER.with(|v| v.set(-1));
        assert!(matches!(result, Err(Error::NoMemory)));
        assert!(!page.view().closed && !page.view().inflight);
        assert_eq!(gate.view().2, 0);
        FAIL_AFTER.with(|v| v.set(failure));
        let result = Gate::try_new(8192);
        FAIL_AFTER.with(|v| v.set(-1));
        assert!(matches!(result, Err(Error::NoMemory)));
    }
}
#[test]
fn overfull_page_runtime_rolls_back_only_rejected_page() {
    let (gate, first) = fixture(8192, 0);
    let second = Page::try_new(&all(&gate, 0), 4096).unwrap();
    let budget = Budget::try_new([4, 16384]).unwrap();
    let runtime = PageRuntime::<8, 4, 1, 2>::try_new().unwrap();
    first.notice_write(&all(&gate, 0)).unwrap();
    second.notice_write(&all(&gate, 0)).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = first
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    let io = runtime.submit(submission, work).unwrap();
    let submission = runtime.prepare(budget.reserve([1, 4096]).unwrap()).unwrap();
    let work = second
        .try_close(all(&gate, 0), SnapshotReservation::try_new().unwrap())
        .ok()
        .unwrap()
        .seal_metadata();
    assert!(matches!(
        runtime.submit(submission, work),
        Err(Error::Capacity)
    ));
    assert!(first.view().inflight && !first.view().pending);
    assert!(!second.view().inflight && second.view().pending);
    assert_eq!(budget.usage().0, [1, 4096]);
    runtime.complete(io.id(), Ok(())).unwrap();
    assert_eq!(budget.usage().0, [0, 0]);
}
