//! Fixed recovery execution slots for an existing executor's poll/timer hooks.
//! Isolated single-dispatcher core: no IRQ, kernel queue or device adapter is installed.
//! Backend calls run without a spin guard. The caller must serialize dispatch and C entry.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobId {
    root: u64,
    slot: usize,
    generation: u64,
}
static NEXT_LANE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// An errno is never sufficient to infer ownership. The adapter checks C state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Untouched(i32),
    Owned { serial: u64, error: Option<i32> },
    Verified,
}
pub trait Backend {
    fn begin(&mut self) -> Step;
    fn advance(&mut self, serial: u64) -> Step;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Reserved,
    Ready,
    Backoff(u64),
    Parked,
    Verified,
    Untouched(i32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub state: State,
    pub first_error: Option<i32>,
    pub serial: Option<u64>,
    pub attempts: u64,
}
struct Slot<B> {
    backend: B,
    view: View,
}

/// The mount/executor owns the lane; observers own only checked IDs. Never put this
/// lane inside a request Future. Shutdown must explicitly drain all occupied slots.
pub struct RecoveryLane<B, const N: usize> {
    slots: [Option<Slot<B>>; N],
    generations: [u64; N],
    root: u64,
    cursor: usize,
    retry_delay: u64,
}
impl<B: Backend, const N: usize> RecoveryLane<B, N> {
    pub fn try_new(retry_delay: u64) -> Option<Self> {
        use core::sync::atomic::Ordering;
        if retry_delay == 0 {
            return None;
        }
        let root = NEXT_LANE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .ok()?
            + 1;
        Some(Self {
            slots: core::array::from_fn(|_| None),
            generations: [0; N],
            root,
            cursor: 0,
            retry_delay,
        })
    }
    /// Reserve before invoking any destructive backend call. On capacity failure,
    /// the caller gets its untouched backend/session back, without running begin.
    pub fn reserve(&mut self, backend: B) -> Result<JobId, B> {
        for i in 0..N {
            if self.slots[i].is_none() {
                if let Some(generation) = self.generations[i].checked_add(1) {
                    self.generations[i] = generation;
                    self.slots[i] = Some(Slot {
                        backend,
                        view: View {
                            state: State::Reserved,
                            first_error: None,
                            serial: None,
                            attempts: 0,
                        },
                    });
                    return Ok(JobId {
                        root: self.root,
                        slot: i,
                        generation,
                    });
                }
            }
        }
        Err(backend)
    }
    fn slot(&self, id: JobId) -> Option<&Slot<B>> {
        if id.root != self.root || id.slot >= N || self.generations[id.slot] != id.generation {
            return None;
        }
        self.slots[id.slot].as_ref()
    }
    fn slot_mut(&mut self, id: JobId) -> Option<&mut Slot<B>> {
        if id.root != self.root || id.slot >= N || self.generations[id.slot] != id.generation {
            return None;
        }
        self.slots[id.slot].as_mut()
    }
    pub fn view(&self, id: JobId) -> Option<View> {
        self.slot(id).map(|s| s.view)
    }
    pub fn active(&self) -> usize {
        self.slots.iter().flatten().count()
    }
    pub fn start(&mut self, id: JobId, now: u64) -> Option<View> {
        let delay = self.retry_delay;
        let slot = self.slot_mut(id)?;
        if slot.view.state != State::Reserved {
            return None;
        }
        let step = slot.backend.begin();
        Self::record(slot, step, now, delay, true);
        Some(slot.view)
    }
    fn record(slot: &mut Slot<B>, step: Step, now: u64, delay: u64, initial: bool) {
        // Attempts saturate; lifecycle identities never wrap.
        slot.view.attempts = slot.view.attempts.saturating_add(1);
        match step {
            Step::Untouched(error) if initial => {
                slot.view.first_error = Some(error);
                slot.view.state = State::Untouched(error);
            }
            Step::Owned { serial, error } => {
                if slot.view.serial.is_some_and(|old| old != serial) {
                    // Adapter identity mismatch cannot silently retire resources.
                    slot.view.state = State::Parked;
                    return;
                }
                slot.view.serial = Some(serial);
                if let Some(error) = error {
                    if slot.view.first_error.is_none() {
                        slot.view.first_error = Some(error);
                    }
                    slot.view.state = now
                        .checked_add(delay)
                        .map(State::Backoff)
                        .unwrap_or(State::Parked);
                } else {
                    slot.view.state = State::Ready;
                }
            }
            Step::Verified => slot.view.state = State::Verified,
            Step::Untouched(_) => slot.view.state = State::Parked,
        }
    }
    /// Called by the existing executor dispatch hook, with monotonic time. At most
    /// one bounded backend batch per call; repeated EIO cannot self-enqueue a busy loop.
    pub fn poll_one(&mut self, now: u64) -> Option<JobId> {
        for offset in 0..N {
            let index = (self.cursor + offset) % N;
            let ready = self.slots[index]
                .as_ref()
                .is_some_and(|s| match s.view.state {
                    State::Ready => true,
                    State::Backoff(until) => now >= until,
                    _ => false,
                });
            if !ready {
                continue;
            }
            self.cursor = (index + 1) % N;
            let slot = self.slots[index].as_mut().unwrap();
            let serial = slot.view.serial.expect("owned recovery has a serial");
            let step = slot.backend.advance(serial);
            Self::record(slot, step, now, self.retry_delay, false);
            return Some(JobId {
                root: self.root,
                slot: index,
                generation: self.generations[index],
            });
        }
        None
    }
    /// The scheduler can arm a pre-reserved timer from this value. An idle lane
    /// needs no polling. A parked protocol fault requires explicit diagnosis.
    pub fn next_deadline(&self) -> Option<u64> {
        self.slots
            .iter()
            .flatten()
            .filter_map(|s| match s.view.state {
                State::Backoff(t) => Some(t),
                _ => None,
            })
            .min()
    }
    /// Generation-checked external retry hint. It does not bypass the backoff deadline.
    pub fn notify(&self, id: JobId) -> bool {
        self.slot(id).is_some()
    }
    pub fn cancel_unstarted(&mut self, id: JobId) -> Option<B> {
        if self.view(id)?.state != State::Reserved {
            return None;
        }
        self.slots[id.slot].take().map(|s| s.backend)
    }
    /// Return responsibility only after no mutation started, or verified terminal state.
    /// First EIO must never call this while the C record still owns recovery.
    pub fn retire(&mut self, id: JobId) -> Option<B> {
        match self.view(id)?.state {
            State::Verified | State::Untouched(_) => self.slots[id.slot].take().map(|s| s.backend),
            _ => None,
        }
    }
}
impl<B, const N: usize> Drop for RecoveryLane<B, N> {
    fn drop(&mut self) {
        assert!(
            self.slots.iter().all(Option::is_none),
            "mount must drain recovery lane before shutdown"
        );
    }
}
