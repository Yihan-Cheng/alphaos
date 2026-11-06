//! Executable page writeback metadata protocol. No PTEs, physical page copying or backend I/O.
//! seal_metadata must be placed AFTER real alias revoke/TLB/stable-copy by a future adapter.
use crate::{
    range::{ByteRange, RangeGate, RangePermit},
    Credit, Error, Event, Observation, OperationId, Prepared, Runtime, ShortLock,
};
use alloc::sync::Arc;

pub const PAGE_BYTES: u64 = 4096;
struct Completion<const W: usize> {
    generation: u64,
    result: ShortLock<Option<Result<(), Error>>>,
    done: Arc<Event<W>>,
}
/// All fallible allocation happens before the copy gate is closed.
pub struct SnapshotReservation<const W: usize> {
    record: Arc<Completion<W>>,
}
impl<const W: usize> SnapshotReservation<W> {
    pub fn try_new() -> Result<Self, Error> {
        let done = Event::try_new()?;
        let record = Arc::try_new(Completion {
            generation: 0,
            result: ShortLock::new(None),
            done,
        })
        .map_err(|_| Error::NoMemory)?;
        Ok(Self { record })
    }
}
struct State<const W: usize> {
    modified: u64,
    written: u64,
    pending: bool,
    closed: bool,
    inflight: Option<Arc<Completion<W>>>,
}
/// One tracker per canonical page must be supplied by the future unique FileState index.
/// Arc here proves lifetime only; it does not prove backend identity/page uniqueness.
pub struct PageTracker<const W: usize, const Q: usize> {
    gate: Arc<RangeGate<W, Q>>,
    offset: u64,
    epoch: u64,
    state: ShortLock<State<W>>,
    changed: Arc<Event<W>>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageView {
    pub modified: u64,
    pub written: u64,
    pub pending: bool,
    pub closed: bool,
    pub inflight: bool,
}
impl<const W: usize, const Q: usize> PageTracker<W, Q> {
    pub fn try_new(permit: &RangePermit<W, Q>, offset: u64) -> Result<Arc<Self>, Error> {
        if offset % PAGE_BYTES != 0 {
            return Err(Error::Invalid);
        }
        offset.checked_add(PAGE_BYTES).ok_or(Error::Overflow)?;
        if offset >= permit.eof() {
            return Err(Error::Invalid);
        }
        let range = ByteRange {
            start: offset,
            end: (offset + PAGE_BYTES).min(permit.eof()),
        };
        if !permit.covers(&permit.gate, range) {
            return Err(Error::Invalid);
        }
        let changed = Event::try_new()?;
        Arc::try_new(Self {
            gate: Arc::clone(&permit.gate),
            offset,
            epoch: permit.epoch(),
            state: ShortLock::new(State {
                modified: 0,
                written: 0,
                pending: false,
                closed: false,
                inflight: None,
            }),
            changed,
        })
        .map_err(|_| Error::NoMemory)
    }
    fn bytes(&self, permit: &RangePermit<W, Q>) -> Result<ByteRange, Error> {
        if !Arc::ptr_eq(&self.gate, &permit.gate) {
            return Err(Error::Invalid);
        }
        if permit.epoch() != self.epoch {
            return Err(Error::Stale);
        }
        if self.offset >= permit.eof() {
            return Err(Error::Invalid);
        }
        let range = ByteRange {
            start: self.offset,
            end: (self.offset + PAGE_BYTES).min(permit.eof()),
        };
        if !permit.covers(&self.gate, range) {
            return Err(Error::Invalid);
        }
        Ok(range)
    }
    /// Metadata notice only: actual buffered writes/PTE grants need their own content guards.
    pub fn notice_write(&self, permit: &RangePermit<W, Q>) -> Result<u64, Error> {
        self.bytes(permit)?;
        let mut s = self.state.lock();
        if s.closed {
            return Err(Error::Busy);
        }
        if !s.pending {
            s.modified = s.modified.checked_add(1).ok_or(Error::Overflow)?;
            s.pending = true;
        }
        Ok(s.modified)
    }
    pub fn view(&self) -> PageView {
        let s = self.state.lock();
        PageView {
            modified: s.modified,
            written: s.written,
            pending: s.pending,
            closed: s.closed,
            inflight: s.inflight.is_some(),
        }
    }
    pub fn try_close(
        self: &Arc<Self>,
        permit: RangePermit<W, Q>,
        mut reserve: SnapshotReservation<W>,
    ) -> Result<ClosedPage<W, Q>, (Error, RangePermit<W, Q>, SnapshotReservation<W>)> {
        let range = match self.bytes(&permit) {
            Ok(range) => range,
            Err(e) => return Err((e, permit, reserve)),
        };
        let mut s = self.state.lock();
        if s.closed || s.inflight.is_some() {
            return Err((Error::Busy, permit, reserve));
        }
        if !s.pending {
            return Err((Error::Invalid, permit, reserve));
        }
        // No shared copies exist yet; initialization does not allocate or expose this record.
        Arc::get_mut(&mut reserve.record)
            .expect("private reservation")
            .generation = s.modified;
        s.closed = true;
        Ok(ClosedPage {
            page: Arc::clone(self),
            permit: Some(permit),
            reserve: Some(reserve),
            range,
        })
    }
    pub fn capture(self: &Arc<Self>, permit: RangePermit<W, Q>) -> Result<PageTarget<W, Q>, Error> {
        self.bytes(&permit)?;
        let s = self.state.lock();
        Ok(PageTarget {
            page: Arc::clone(self),
            target: s.modified,
            entry: s.inflight.clone(),
            permit,
        })
    }
}
/// A metadata copy-window reservation. Dropping before seal reopens the gate without losing dirty.
pub struct ClosedPage<const W: usize, const Q: usize> {
    page: Arc<PageTracker<W, Q>>,
    permit: Option<RangePermit<W, Q>>,
    reserve: Option<SnapshotReservation<W>>,
    range: ByteRange,
}
impl<const W: usize, const Q: usize> ClosedPage<W, Q> {
    /// Only seals software state. The real copy/alias/TLB proof is NOT implemented in this module.
    pub fn seal_metadata(mut self) -> Writeback<W, Q> {
        let record = self.reserve.take().expect("live close reservation").record;
        {
            let mut s = self.page.state.lock();
            assert!(s.closed && s.inflight.is_none());
            assert_eq!(record.generation, s.modified);
            s.pending = false;
            s.inflight = Some(Arc::clone(&record));
            s.closed = false;
        }
        let work = Writeback {
            page: Arc::clone(&self.page),
            record,
            permit: self.permit.take(),
            range: self.range,
            finished: false,
        };
        let _ = self.page.changed.notify();
        work
    }
}
impl<const W: usize, const Q: usize> Drop for ClosedPage<W, Q> {
    fn drop(&mut self) {
        if self.reserve.is_none() {
            return;
        }
        self.page.state.lock().closed = false;
        let _ = self.page.changed.notify();
    }
}
/// Page has only a forward reference to the completion record, no reference back from record.
/// Runtime owns this payload after submit, retaining page + range + completion independently.
pub struct Writeback<const W: usize, const Q: usize> {
    page: Arc<PageTracker<W, Q>>,
    record: Arc<Completion<W>>,
    permit: Option<RangePermit<W, Q>>,
    range: ByteRange,
    finished: bool,
}
impl<const W: usize, const Q: usize> Writeback<W, Q> {
    pub fn generation(&self) -> u64 {
        self.record.generation
    }
    pub fn bytes(&self) -> ByteRange {
        self.range
    }
    fn finish(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        if self.finished {
            return Err(Error::Stale);
        }
        let old = {
            let mut s = self.page.state.lock();
            if !s
                .inflight
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, &self.record))
            {
                return Err(Error::Stale);
            }
            if result.is_ok() {
                s.written = s.written.max(self.record.generation);
            } else {
                s.pending = true;
            }
            // An older successful round never clears a later dirty round.
            s.pending |= s.modified > self.record.generation;
            *self.record.result.lock() = Some(result);
            s.inflight.take()
        };
        self.finished = true;
        drop(old);
        // Release range only after the page result is committed, never under PageMeta.
        drop(self.permit.take());
        let _ = self.record.done.notify();
        let _ = self.page.changed.notify();
        Ok(())
    }
}
impl<const W: usize, const Q: usize> Drop for Writeback<W, Q> {
    fn drop(&mut self) {
        // Pre-submit cancellation only. Submitted work cannot drop with its observer: the root
        // owns it and PageRuntime::complete calls finish before releasing that ownership.
        if !self.finished {
            self.finish(Err(Error::Cancelled))
                .expect("live writeback cancellation");
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetStatus {
    Covered,
    Waiting,
    NeedsSnapshot,
    Failed(Error),
}
pub struct PageTarget<const W: usize, const Q: usize> {
    page: Arc<PageTracker<W, Q>>,
    target: u64,
    entry: Option<Arc<Completion<W>>>,
    permit: RangePermit<W, Q>,
}
impl<const W: usize, const Q: usize> PageTarget<W, Q> {
    pub fn generation(&self) -> u64 {
        self.target
    }
    pub fn status(&self) -> TargetStatus {
        if let Some(entry) = &self.entry {
            match *entry.result.lock() {
                None => return TargetStatus::Waiting,
                Some(Err(error)) => return TargetStatus::Failed(error),
                Some(Ok(())) => (),
            }
        }
        if self.page.state.lock().written >= self.target {
            TargetStatus::Covered
        } else {
            TargetStatus::NeedsSnapshot
        }
    }
    pub async fn wait_entry(&self) -> Result<(), Error> {
        if let Some(entry) = &self.entry {
            loop {
                let epoch = entry.done.epoch();
                if let Some(result) = *entry.result.lock() {
                    return result;
                }
                entry.done.listen(epoch)?.await?;
            }
        }
        Ok(())
    }
    /// A finite child grant from this fixed target, valid despite an already queued truncate.
    pub fn snapshot_permit(&mut self) -> Result<RangePermit<W, Q>, Error> {
        let range = self.page.bytes(&self.permit)?;
        self.permit.derive(range)
    }
    pub fn associate(&mut self, work: &Writeback<W, Q>) -> Result<(), Error> {
        if !Arc::ptr_eq(&self.page, &work.page) || work.generation() < self.target {
            return Err(Error::Invalid);
        }
        match self.status() {
            TargetStatus::Waiting => return Err(Error::Busy),
            TargetStatus::Failed(error) => return Err(error),
            _ => (),
        }
        self.entry = Some(Arc::clone(&work.record));
        Ok(())
    }
}
/// Completion/Op allocation is prepared before closing the copy gate, then filled by move.
pub struct PageSubmission<const W: usize, const Q: usize, const K: usize> {
    prepared: Prepared<Option<Writeback<W, Q>>, K, W>,
}
pub type PageObservation<const W: usize, const Q: usize, const K: usize> =
    Observation<Option<Writeback<W, Q>>, K, W>;
pub struct PageRuntime<const W: usize, const Q: usize, const N: usize, const K: usize> {
    root: Runtime<Option<Writeback<W, Q>>, N, K, W>,
}
impl<const W: usize, const Q: usize, const N: usize, const K: usize> PageRuntime<W, Q, N, K> {
    pub fn try_new() -> Result<Self, Error> {
        Ok(Self {
            root: Runtime::try_new()?,
        })
    }
    pub fn prepare(&self, credit: Credit<K>) -> Result<PageSubmission<W, Q, K>, Error> {
        Ok(PageSubmission {
            prepared: Prepared::try_new(None, credit)?,
        })
    }
    pub fn submit(
        &self,
        mut submission: PageSubmission<W, Q, K>,
        work: Writeback<W, Q>,
    ) -> Result<PageObservation<W, Q, K>, Error> {
        assert!(submission.prepared.replace_payload(Some(work)).is_none());
        self.root
            .submit(submission.prepared)
            .map_err(|(error, cancelled)| {
                drop(cancelled);
                error
            })
    }
    /// Backend shared error publication is still the future adapter's responsibility.
    pub fn complete(&self, id: OperationId, result: Result<(), Error>) -> Result<(), Error> {
        self.root.complete_with(id, result, |work, status| {
            work.as_mut().ok_or(Error::Stale)?.finish(status)
        })
    }
    pub fn active(&self) -> usize {
        self.root.active()
    }
}
