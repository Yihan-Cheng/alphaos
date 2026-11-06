//! AlphaOS S4-02 executable coordination foundation, isolated from the production kernel.
//! IRQ masking, task lock-rank hooks and the production executor adapter remain separate work.
#![no_std]
#![feature(allocator_api, must_not_suspend)]
extern crate alloc;
pub mod page;
pub mod range;
pub mod recovery;
pub mod dispatch;
use alloc::sync::Arc;
use core::{
    cell::UnsafeCell,
    future::Future,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    pin::Pin,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    task::{Context, Poll, Waker},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Capacity,
    NoMemory,
    Overflow,
    Stale,
    Io,
    Busy,
    Invalid,
    Cancelled,
}

// Internal prototype lock. This does NOT disable interrupts: do not install in IRQ paths.
struct ShortLock<T> {
    held: AtomicBool,
    data: UnsafeCell<T>,
}
unsafe impl<T: Send> Sync for ShortLock<T> {}
impl<T> ShortLock<T> {
    fn new(data: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            data: UnsafeCell::new(data),
        }
    }
    fn lock(&self) -> Guard<'_, T> {
        while self
            .held
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Guard {
            lock: self,
            _local: PhantomData,
        }
    }
}
#[must_not_suspend = "release prototype short lock before awaiting"]
struct Guard<'a, T> {
    lock: &'a ShortLock<T>,
    _local: PhantomData<*mut ()>,
}
impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}
impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}
impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.held.store(false, Ordering::Release);
    }
}

struct WaitSlot {
    occupied: bool,
    serial: u64,
    waker: Option<Waker>,
}
struct EventState<const N: usize> {
    epoch: u64,
    exhausted: bool,
    slots: [WaitSlot; N],
}
/// A monotonic event with fixed-capacity waiter slots. Event changes are hints to recheck
/// the caller's condition, not permission to reuse an old VMA/page/PTE.
pub struct Event<const N: usize> {
    state: ShortLock<EventState<N>>,
}
impl<const N: usize> Event<N> {
    pub fn try_new() -> Result<Arc<Self>, Error> {
        Arc::try_new(Self {
            state: ShortLock::new(EventState {
                epoch: 0,
                exhausted: false,
                slots: core::array::from_fn(|_| WaitSlot {
                    occupied: false,
                    serial: 0,
                    waker: None,
                }),
            }),
        })
        .map_err(|_| Error::NoMemory)
    }
    pub fn epoch(&self) -> u64 {
        self.state.lock().epoch
    }
    /// Reserve before entering a page/VM critical section; overflow never wraps a token.
    pub fn listen(self: &Arc<Self>, observed: u64) -> Result<Wait<N>, Error> {
        let mut s = self.state.lock();
        if s.exhausted {
            return Err(Error::Overflow);
        }
        let (index, slot) = s
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, slot)| !slot.occupied && slot.serial < u64::MAX)
            .ok_or(Error::Capacity)?;
        slot.serial += 1;
        slot.occupied = true;
        Ok(Wait {
            event: Arc::clone(self),
            index,
            serial: slot.serial,
            observed,
            finished: false,
        })
    }
    /// Publish the condition first, then notify. Extract under lock, wake/drop outside.
    /// Caller must notify even on terminal errors; exhausted epochs wake everyone with Overflow.
    pub fn notify(&self) -> Result<(), Error> {
        let (wakers, result) = {
            let mut s = self.state.lock();
            let result = match s.epoch.checked_add(1) {
                Some(next) if !s.exhausted => {
                    s.epoch = next;
                    Ok(())
                }
                _ => {
                    s.exhausted = true;
                    Err(Error::Overflow)
                }
            };
            let wakers: [Option<Waker>; N] = core::array::from_fn(|i| s.slots[i].waker.take());
            (wakers, result)
        };
        for waker in wakers.into_iter().flatten() {
            waker.wake();
        }
        result
    }
    pub fn live_waiters(&self) -> usize {
        self.state
            .lock()
            .slots
            .iter()
            .filter(|slot| slot.occupied)
            .count()
    }
}
/// A strong event reference and a generation-checked slot. Dropping it only unregisters itself.
pub struct Wait<const N: usize> {
    event: Arc<Event<N>>,
    index: usize,
    serial: u64,
    observed: u64,
    finished: bool,
}
impl<const N: usize> Future for Wait<N> {
    type Output = Result<(), Error>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert!(!this.finished, "completed Wait must not be polled again");
        // A custom RawWaker may run code on clone/drop; neither occurs under our lock.
        let mut replacement = Some(cx.waker().clone());
        let (ready, old) = {
            let mut s = this.event.state.lock();
            let epoch = s.epoch;
            let exhausted = s.exhausted;
            let slot = &mut s.slots[this.index];
            if !slot.occupied || slot.serial != this.serial {
                (Some(Err(Error::Stale)), None)
            } else if exhausted || epoch != this.observed {
                slot.occupied = false;
                (
                    Some(if exhausted {
                        Err(Error::Overflow)
                    } else {
                        Ok(())
                    }),
                    slot.waker.take(),
                )
            } else {
                // Condition and registration share the same lock: notify cannot pass between them.
                (
                    None,
                    core::mem::replace(&mut slot.waker, replacement.take()),
                )
            }
        };
        drop(old);
        drop(replacement);
        match ready {
            Some(result) => {
                this.finished = true;
                Poll::Ready(result)
            }
            None => Poll::Pending,
        }
    }
}
impl<const N: usize> Drop for Wait<N> {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let old = {
            let mut s = self.event.state.lock();
            let slot = &mut s.slots[self.index];
            if slot.occupied && slot.serial == self.serial {
                slot.occupied = false;
                slot.waker.take()
            } else {
                None
            }
        };
        drop(old);
    }
}

struct Usage<const K: usize> {
    used: [usize; K],
    peak: [usize; K],
}
/// Multi-resource reservation commits all counters or none. Units/limits belong to its adapter.
pub struct Budget<const K: usize> {
    limits: [usize; K],
    usage: ShortLock<Usage<K>>,
}
impl<const K: usize> Budget<K> {
    pub fn try_new(limits: [usize; K]) -> Result<Arc<Self>, Error> {
        Arc::try_new(Self {
            limits,
            usage: ShortLock::new(Usage {
                used: [0; K],
                peak: [0; K],
            }),
        })
        .map_err(|_| Error::NoMemory)
    }
    pub fn reserve(self: &Arc<Self>, amount: [usize; K]) -> Result<Credit<K>, Error> {
        let mut s = self.usage.lock();
        let mut next = [0; K];
        for i in 0..K {
            next[i] = s.used[i].checked_add(amount[i]).ok_or(Error::Overflow)?;
            if next[i] > self.limits[i] {
                return Err(Error::Capacity);
            }
        }
        s.used = next;
        for (i, value) in next.into_iter().enumerate() {
            s.peak[i] = s.peak[i].max(value);
        }
        Ok(Credit {
            budget: Arc::clone(self),
            amount,
        })
    }
    pub fn usage(&self) -> ([usize; K], [usize; K]) {
        let s = self.usage.lock();
        (s.used, s.peak)
    }
}
/// Non-Clone: moving this into an operation is the explicit resource ownership transfer.
pub struct Credit<const K: usize> {
    budget: Arc<Budget<K>>,
    amount: [usize; K],
}
impl<const K: usize> Drop for Credit<K> {
    fn drop(&mut self) {
        let mut s = self.budget.usage.lock();
        for i in 0..K {
            s.used[i] = s.used[i]
                .checked_sub(self.amount[i])
                .expect("credit accounting");
        }
    }
}

struct Operation<T, const K: usize, const W: usize> {
    // Resources are taken only by the runtime completion owner, never by observers.
    resources: ShortLock<Option<(T, Credit<K>)>>,
    result: ShortLock<Option<Result<(), Error>>>,
    done: Arc<Event<W>>,
}
pub struct Prepared<T, const K: usize, const W: usize> {
    op: Arc<Operation<T, K, W>>,
}
impl<T, const K: usize, const W: usize> Prepared<T, K, W> {
    pub fn try_new(payload: T, credit: Credit<K>) -> Result<Self, Error> {
        let done = Event::try_new()?;
        let op = Arc::try_new(Operation {
            resources: ShortLock::new(Some((payload, credit))),
            result: ShortLock::new(None),
            done,
        })
        .map_err(|_| Error::NoMemory)?;
        Ok(Self { op })
    }
    /// Configure an unsubmitted, already allocated operation by moving payloads only.
    pub(crate) fn replace_payload(&mut self, payload: T) -> T {
        let mut resources = self.op.resources.lock();
        let (previous, _) = resources
            .as_mut()
            .expect("unsubmitted operation has resources");
        core::mem::replace(previous, payload)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperationId {
    root: u64,
    sequence: u64,
}
static NEXT_ROOT: AtomicU64 = AtomicU64::new(0);
struct Active<T, const K: usize, const W: usize> {
    id: OperationId,
    completing: bool,
    op: Arc<Operation<T, K, W>>,
}
struct RootState<T, const N: usize, const K: usize, const W: usize> {
    root: u64,
    next: u64,
    active: [Option<Active<T, K, W>>; N],
}
/// Explicit runtime root, independent of the syscall/observer lifetime.
/// The owner must drain it before shutdown; no asynchronous work happens in Drop.
pub struct Runtime<T, const N: usize, const K: usize, const W: usize> {
    state: ShortLock<RootState<T, N, K, W>>,
}
impl<T, const N: usize, const K: usize, const W: usize> Runtime<T, N, K, W> {
    pub fn try_new() -> Result<Self, Error> {
        let root = NEXT_ROOT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Error::Overflow)?
            + 1;
        Ok(Self {
            state: ShortLock::new(RootState {
                root,
                next: 0,
                active: core::array::from_fn(|_| None),
            }),
        })
    }
    /// All allocations happen in Prepared::try_new. Root publication only moves a handle.
    pub fn submit(
        &self,
        prepared: Prepared<T, K, W>,
    ) -> Result<Observation<T, K, W>, (Error, Prepared<T, K, W>)> {
        let mut s = self.state.lock();
        let Some(index) = s.active.iter().position(Option::is_none) else {
            return Err((Error::Capacity, prepared));
        };
        let Some(next) = s.next.checked_add(1) else {
            return Err((Error::Overflow, prepared));
        };
        s.next = next;
        let id = OperationId {
            root: s.root,
            sequence: next,
        };
        let observer = Observation {
            id,
            op: Arc::clone(&prepared.op),
        };
        s.active[index] = Some(Active {
            id,
            completing: false,
            op: prepared.op,
        });
        Ok(observer)
    }
    /// Invoke only after backend completion and shared-error publication by its adapter.
    /// No allocation, VM acquisition, or new range/budget request here.
    pub fn complete(&self, id: OperationId, result: Result<(), Error>) -> Result<(), Error> {
        self.complete_with(id, result, |_, _| Ok(()))
    }
    /// Adapter hook runs outside locks while the root slot still retains completion ownership.
    /// Publish shared errors before invoking this; the hook must not allocate or await.
    pub(crate) fn complete_with(
        &self,
        id: OperationId,
        result: Result<(), Error>,
        commit: impl FnOnce(&mut T, Result<(), Error>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let op = {
            let mut s = self.state.lock();
            let active = s
                .active
                .iter_mut()
                .flatten()
                .find(|a| a.id == id && !a.completing)
                .ok_or(Error::Stale)?;
            active.completing = true;
            Arc::clone(&active.op)
        };
        // Keep the root slot occupied during cleanup; cancellation/duplicate completion cannot
        // release its capacity early. Arbitrary payload destructors run outside short locks.
        let mut resources = { op.resources.lock().take() };
        let commit_result = commit(
            &mut resources.as_mut().expect("completion resources").0,
            result,
        );
        drop(resources);
        *op.result.lock() = Some(commit_result.and(result));
        let retired = {
            let mut s = self.state.lock();
            let index = s
                .active
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.id == id))
                .expect("completion retains its root slot");
            s.active[index].take()
        };
        drop(retired);
        op.done.notify()
    }

    pub fn active(&self) -> usize {
        self.state
            .lock()
            .active
            .iter()
            .filter(|a| a.is_some())
            .count()
    }
}
impl<T, const N: usize, const K: usize, const W: usize> Drop for Runtime<T, N, K, W> {
    fn drop(&mut self) {
        assert_eq!(
            self.active(),
            0,
            "runtime must explicitly drain submitted operations"
        );
    }
}
pub struct Observation<T, const K: usize, const W: usize> {
    id: OperationId,
    op: Arc<Operation<T, K, W>>,
}
impl<T, const K: usize, const W: usize> Clone for Observation<T, K, W> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            op: Arc::clone(&self.op),
        }
    }
}
impl<T, const K: usize, const W: usize> Observation<T, K, W> {
    pub fn id(&self) -> OperationId {
        self.id
    }
    pub fn result(&self) -> Option<Result<(), Error>> {
        *self.op.result.lock()
    }
    pub async fn wait(&self) -> Result<(), Error> {
        loop {
            // Read event version BEFORE checking result: completion cannot be lost between them.
            let epoch = self.op.done.epoch();
            if let Some(result) = self.result() {
                return result;
            }
            self.op.done.listen(epoch)?.await?;
        }
    }
}
