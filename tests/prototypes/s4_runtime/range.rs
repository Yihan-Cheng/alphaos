//! File-wide EOF gate, shared finite work and a bounded FIFO of length changes.
//! No backend mutation is performed here; commit follows backend/VM success in its adapter.
use crate::{Error, Event, ShortLock};
use alloc::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}
impl ByteRange {
    pub fn new(start: u64, len: u64) -> Result<Self, Error> {
        Ok(Self {
            start,
            end: start.checked_add(len).ok_or(Error::Overflow)?,
        })
    }
    fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.start <= other.end && other.end <= self.end
    }
}
#[derive(Clone, Copy)]
struct Change {
    id: u64,
    new_eof: u64,
}
struct State<const Q: usize> {
    eof: u64,
    epoch: u64,
    active: usize,
    next: u64,
    exclusive: Option<Change>,
    queue: [Option<Change>; Q],
    poisoned: bool,
}
pub struct RangeGate<const W: usize, const Q: usize> {
    state: ShortLock<State<Q>>,
    changed: Arc<Event<W>>,
}
impl<const W: usize, const Q: usize> RangeGate<W, Q> {
    pub fn try_new(eof: u64) -> Result<Arc<Self>, Error> {
        let changed = Event::try_new()?;
        Arc::try_new(Self {
            state: ShortLock::new(State {
                eof,
                epoch: 0,
                active: 0,
                next: 0,
                exclusive: None,
                queue: core::array::from_fn(|_| None),
                poisoned: false,
            }),
            changed,
        })
        .map_err(|_| Error::NoMemory)
    }
    /// Admissions are shared. A queued change stops independent newcomers, not finite children.
    pub fn try_acquire(
        self: &Arc<Self>,
        range: ByteRange,
        children: usize,
    ) -> Result<RangePermit<W, Q>, Error> {
        if range.start > range.end || children > 8192 {
            return Err(Error::Invalid);
        }
        let mut s = self.state.lock();
        if s.poisoned {
            return Err(Error::Io);
        }
        if s.exclusive.is_some() || s.queue.iter().any(Option::is_some) {
            return Err(Error::Busy);
        }
        s.active = s.active.checked_add(1).ok_or(Error::Overflow)?;
        Ok(RangePermit {
            gate: Arc::clone(self),
            range,
            eof: s.eof,
            epoch: s.epoch,
            children,
        })
    }
    pub async fn acquire(
        self: &Arc<Self>,
        range: ByteRange,
        children: usize,
    ) -> Result<RangePermit<W, Q>, Error> {
        loop {
            let epoch = self.changed.epoch();
            match self.try_acquire(range, children) {
                Err(Error::Busy) => self.changed.listen(epoch)?.await?,
                result => return result,
            }
        }
    }
    /// Bounded accepted queue: no allocation and no reordering of accepted changes.
    pub fn queue_change(self: &Arc<Self>, new_eof: u64) -> Result<ChangeRequest<W, Q>, Error> {
        let mut s = self.state.lock();
        if s.poisoned {
            return Err(Error::Io);
        }
        let index = s
            .queue
            .iter()
            .position(Option::is_none)
            .ok_or(Error::Capacity)?;
        let id = s.next.checked_add(1).ok_or(Error::Overflow)?;
        s.next = id;
        s.queue[index] = Some(Change { id, new_eof });
        Ok(ChangeRequest {
            gate: Arc::clone(self),
            id,
            queued: true,
        })
    }
    pub fn view(&self) -> (u64, u64, usize, usize, bool) {
        let s = self.state.lock();
        (
            s.eof,
            s.epoch,
            s.active,
            s.queue.iter().flatten().count(),
            s.exclusive.is_some(),
        )
    }
}
/// A non-Clone lifetime permit, including a snapshot of EOF and epoch.
/// Child allowance is consumed monotonically: children cannot derive more children.
pub struct RangePermit<const W: usize, const Q: usize> {
    pub(crate) gate: Arc<RangeGate<W, Q>>,
    pub(crate) range: ByteRange,
    pub(crate) eof: u64,
    epoch: u64,
    children: usize,
}
impl<const W: usize, const Q: usize> RangePermit<W, Q> {
    pub fn eof(&self) -> u64 {
        self.eof
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn derive(&mut self, range: ByteRange) -> Result<Self, Error> {
        if !self.range.contains(range) {
            return Err(Error::Invalid);
        }
        if self.children == 0 {
            return Err(Error::Capacity);
        }
        let mut s = self.gate.state.lock();
        if s.poisoned {
            return Err(Error::Io);
        }
        assert_eq!(s.epoch, self.epoch, "live permit prevents EOF change");
        assert!(s.exclusive.is_none());
        s.active = s.active.checked_add(1).ok_or(Error::Overflow)?;
        self.children -= 1;
        Ok(Self {
            gate: Arc::clone(&self.gate),
            range,
            eof: self.eof,
            epoch: self.epoch,
            children: 0,
        })
    }
    pub(crate) fn covers(&self, gate: &Arc<RangeGate<W, Q>>, range: ByteRange) -> bool {
        Arc::ptr_eq(&self.gate, gate) && self.range.contains(range)
    }
}
impl<const W: usize, const Q: usize> Drop for RangePermit<W, Q> {
    fn drop(&mut self) {
        let notify = {
            let mut s = self.gate.state.lock();
            s.active = s.active.checked_sub(1).expect("range permit balance");
            s.active == 0
        };
        if notify {
            let _ = self.gate.changed.notify();
        }
    }
}
pub struct ChangeRequest<const W: usize, const Q: usize> {
    gate: Arc<RangeGate<W, Q>>,
    id: u64,
    queued: bool,
}
impl<const W: usize, const Q: usize> ChangeRequest<W, Q> {
    pub fn try_activate(&mut self) -> Result<Option<ChangePermit<W, Q>>, Error> {
        if !self.queued {
            return Err(Error::Stale);
        }
        let mut s = self.gate.state.lock();
        if s.poisoned {
            return Err(Error::Io);
        }
        let first = s
            .queue
            .iter()
            .flatten()
            .min_by_key(|c| c.id)
            .ok_or(Error::Stale)?;
        if first.id != self.id || s.active != 0 || s.exclusive.is_some() {
            return Ok(None);
        }
        let index = s
            .queue
            .iter()
            .position(|c| c.is_some_and(|c| c.id == self.id))
            .unwrap();
        let change = s.queue[index].take().unwrap();
        s.exclusive = Some(change);
        self.queued = false;
        Ok(Some(ChangePermit {
            gate: Arc::clone(&self.gate),
            change,
            released: false,
        }))
    }
    pub async fn acquire(mut self) -> Result<ChangePermit<W, Q>, Error> {
        loop {
            let epoch = self.gate.changed.epoch();
            if let Some(permit) = self.try_activate()? {
                return Ok(permit);
            }
            self.gate.changed.listen(epoch)?.await?;
        }
    }
}
impl<const W: usize, const Q: usize> Drop for ChangeRequest<W, Q> {
    fn drop(&mut self) {
        if !self.queued {
            return;
        }
        {
            let mut s = self.gate.state.lock();
            if let Some(index) = s
                .queue
                .iter()
                .position(|c| c.is_some_and(|c| c.id == self.id))
            {
                s.queue[index] = None;
            }
        }
        let _ = self.gate.changed.notify();
    }
}
pub struct ChangePermit<const W: usize, const Q: usize> {
    gate: Arc<RangeGate<W, Q>>,
    change: Change,
    released: bool,
}
impl<const W: usize, const Q: usize> ChangePermit<W, Q> {
    /// Call only after the adapter has revoked mappings and completed backend resize.
    /// This publishes logical EOF, not a claim that any backend operation has run.
    pub fn commit(mut self) -> Result<(), Error> {
        let result = {
            let mut s = self.gate.state.lock();
            assert_eq!(s.exclusive.map(|c| c.id), Some(self.change.id));
            match s.epoch.checked_add(1) {
                Some(next) => {
                    s.eof = self.change.new_eof;
                    s.epoch = next;
                    Ok(())
                }
                None => {
                    s.poisoned = true;
                    Err(Error::Overflow)
                }
            }
        };
        self.release();
        result
    }
    /// If backend mutation is uncertain, do not resume operations against an invented old EOF.
    pub fn fail_uncertain(mut self) {
        self.gate.state.lock().poisoned = true;
        self.release();
    }
    fn release(&mut self) {
        if self.released {
            return;
        }
        self.gate.state.lock().exclusive = None;
        self.released = true;
        let _ = self.gate.changed.notify();
    }
}
impl<const W: usize, const Q: usize> Drop for ChangePermit<W, Q> {
    /// Cancellation before any backend mutation reopens admissions at the original EOF.
    /// The production adapter must transfer a submitted resize to its completion owner.
    fn drop(&mut self) {
        self.release();
    }
}
