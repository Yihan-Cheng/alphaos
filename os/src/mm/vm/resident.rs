//! Resident pages of a user VMA. Small, dense mappings grow
//! from the first touched VPN. A sparse jump or an incompatible merge
//! moves the owning references to the ordinary ordered map exactly once.
//! Reserving a large virtual range never allocates a corresponding array.
use super::{FrameTracker, StrongArc, VirtPageNum as Vpn};
use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};
use core::ops::Range;

type Frame = StrongArc<FrameTracker>;
type Tree = BTreeMap<Vpn, Frame>;
pub(super) const MAX_SLOTS: usize = 32768;

#[derive(Clone)]
pub(super) enum Resident {
    Linear { base: usize, slots: Vec<Option<Frame>>, live: usize },
    Tree(Tree),
    // Only for private, write-protected areas. The inner resident map is
    // always Linear or Tree. Hardware page tables remain per process.
    Frozen(Arc<Resident>),
}

impl Default for Resident {
    fn default() -> Self { Self::Tree(Tree::new()) }
}

impl Resident {
    pub(super) fn linear() -> Self {
        Self::Linear { base: 0, slots: Vec::new(), live: 0 }
    }

    // Share the slot array / sparse tree as one owner across descendants.
    // Individual references must be restored before granting write access,
    // because the COW fault handler tests each frame's strong count.
    #[cfg(not(feature = "smp"))]
    pub(super) fn freeze(&mut self) {
        if !matches!(self, Self::Frozen(_)) && self.len() >= 4 {
            if let Self::Tree(_) = self {
                self.compact_for_fork();
            }
            *self = Self::Frozen(Arc::new(core::mem::take(self)));
        }
    }

    // An early jump to distant ELF code may have promoted a mostly empty
    // range to a tree. By fork time it can be dense enough to use the
    // bounded slot walker. Move, never duplicate, the existing owners;
    // no holes acquire pages and the hardware mappings stay unchanged.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn compact_for_fork(&mut self) {
        let Self::Tree(tree) = self else { return };
        let live = tree.len();
        if !(8..=512).contains(&live) { return; }
        let base = tree.first_key_value().unwrap().0.0;
        let last = tree.last_key_value().unwrap().0.0;
        if last - base >= 512 || last - base >= 8 * live { return; }
        let span = last - base + 1;
        let mut slots = Vec::new();
        if !crate::mm::allocator::heap_allocator::metadata_headroom()
            || slots.try_reserve_exact(span).is_err()
        { return; }
        slots.resize_with(span, || None);
        for (vpn, frame) in core::mem::take(tree) {
            slots[vpn.0 - base] = Some(frame);
        }
        *self = Self::Linear { base, slots, live };
    }

    #[inline]
    pub(super) fn view(&self) -> &Self {
        if let Self::Frozen(map) = self { map.as_ref() } else { self }
    }

    #[inline]
    pub(super) fn detach(&mut self) {
        if matches!(self, Self::Frozen(_)) { self.detach_slow(); }
    }

    #[inline(never)]
    fn detach_slow(&mut self) {
        let Self::Frozen(map) = core::mem::take(self) else { unreachable!() };
        *self = Arc::unwrap_or_clone(map);
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self.view() {
            Self::Linear { live, .. } => *live,
            Self::Tree(t) => t.len(),
            Self::Frozen(_) => unreachable!(),
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool { self.len() == 0 }

    // The detach path already moved out every owner in this suffix.
    // Do not visit the whole run again just to drop None values.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(super) fn trim_vacant(slots: &mut Vec<Option<Frame>>, keep: usize) {
        assert!(keep <= slots.len());
        debug_assert!(slots[keep..].iter().all(Option::is_none));
        // SAFETY: strictly a shrink. The surviving prefix is unchanged
        // and fully initialized. None has no resources to release.
        unsafe { slots.set_len(keep); }
    }

    // Only for mappings already detached from their address space.
    // mremap must retain its owners and therefore never calls this.
    #[inline]
    pub(super) fn retire_batch(&mut self) {
        #[cfg(not(feature = "smp"))]
        if let Self::Linear { slots, live, .. } = self {
            // Transfer small detached mappings in a single batch too.
            // Avoid walking long, mostly empty arrays for a few frames.
            if *live >= 16 || (*live != 0 && slots.len() <= 32) {
                crate::mm::allocator::release_detached(slots);
                Self::trim_vacant(slots, 0);
                *live = 0;
            }
        }
    }

    pub(super) fn clear(&mut self) {
        match self {
            Self::Linear { slots, live, .. } => {
                slots.clear();
                *live = 0;
            }
            Self::Tree(t) => t.clear(),
            Self::Frozen(_) => *self = Self::linear(),
        }
    }

    #[inline]
    pub(super) fn get(&self, vpn: &Vpn) -> Option<&Frame> {
        match self.view() {
            Self::Linear { base, slots, .. } => slots.get(vpn.0.wrapping_sub(*base))?.as_ref(),
            Self::Tree(t) => t.get(vpn),
            Self::Frozen(_) => unreachable!(),
        }
    }

    #[inline]
    pub(super) fn get_mut(&mut self, vpn: &Vpn) -> Option<&mut Frame> {
        self.detach();
        match self {
            Self::Linear { base, slots, .. } => slots.get_mut(vpn.0.wrapping_sub(*base))?.as_mut(),
            Self::Tree(t) => t.get_mut(vpn),
            Self::Frozen(_) => unreachable!(),
        }
    }

    #[inline]
    pub(super) fn ends_at(&self, end: Vpn) -> bool {
        match self.view() {
            Self::Linear { base, slots, .. } =>
                *base + slots.len() == end.0 && slots.last().is_some_and(Option::is_some),
            Self::Frozen(_) => unreachable!(),
            Self::Tree(t) => t.last_key_value().is_some_and(|(&vpn, _)| vpn + 1 == end),
        }
    }

    // No frame or PTE has changed on failure. Limit growth to short
    // holes (at most 16 slots per live page) and a 256 KiB index.
    #[inline(always)]
    pub(super) fn prepare(&mut self, vpn: Vpn, count: usize) -> bool {
        let Self::Linear { base, slots, live } = self else { return false };
        if *live == 0 {
            *base = vpn.0;
            slots.clear();
        }
        let offset = vpn.0.wrapping_sub(*base);
        // Reuse a hole without repeating capacity and density checks.
        // Subtract before adding so large sparse jumps cannot wrap.
        if offset >= MAX_SLOTS || count > MAX_SLOTS - offset { return false; }
        let n = offset + count;
        if n <= slots.len() { return true; }
        if offset >= slots.len() && offset > (*live + 1) * 16 { return false; }
        if n > slots.capacity() && !Self::grow_slots(slots, n) { return false; }
        if n == slots.len() + 1 {
            slots.push(None);
        } else {
            slots.resize_with(n, || None);
        }
        true
    }

    // One allocation for each doubling. Keep the allocator out of
    // inlined single-page fault and anonymous prefill code.
    #[inline(never)]
    pub(super) fn grow_slots(slots: &mut Vec<Option<Frame>>, n: usize) -> bool {
        slots.try_reserve_exact(n.next_power_of_two().max(4) - slots.len()).is_ok()
    }

    #[inline]
    pub(super) fn insert(&mut self, vpn: Vpn, f: Frame) {
        self.detach();
        if self.prepare(vpn, 1) || self.prepend(vpn) {
            if let Self::Linear { base, slots, live } = self {
                *live += usize::from(slots[vpn.0 - *base].replace(f).is_none());
                return;
            }
        }
        self.tree().insert(vpn, f);
    }

    // Stacks grow downwards and an ELF entry point need not be the
    // first page. Move existing owners *without cloning* only in a
    // small window. A longer descending run switches to the tree once,
    // so a large sparse mapping cannot trigger quadratic copying.
    #[inline(never)]
    fn prepend(&mut self, vpn: Vpn) -> bool {
        let Self::Linear { base, slots, live } = self else { return false };
        if vpn.0 >= *base || *live == 0 { return false; }
        let n = *base - vpn.0;
        let len = slots.len();
        if n > 512 || len + n > 512 || len + n > (*live + 1) * 16 { return false; }
        if slots.try_reserve(n).is_err() { return false; }
        slots.resize_with(len + n, || None);
        slots.rotate_right(n);
        *base = vpn.0;
        true
    }

    #[cold]
    fn promote(&mut self) {
        let Self::Linear { base, slots, .. } = self else { return };
        let mut tree = Tree::new();
        for (i, frame) in slots.drain(..).enumerate() {
            if let Some(f) = frame { tree.insert(Vpn(*base + i), f); }
        }
        *self = Self::Tree(tree);
    }

    #[inline]
    pub(super) fn tree(&mut self) -> &mut Tree {
        self.detach();
        if matches!(self, Self::Linear { .. }) { self.promote(); }
        let Self::Tree(t) = self else { unreachable!() };
        t
    }

    pub(super) fn split_off(&mut self, vpn: &Vpn) -> Self {
        self.detach();
        if let Self::Linear { base, slots, live } = self {
            if *live == 0 || vpn.0 >= *base + slots.len() { return Self::linear(); }
            if vpn.0 <= *base { return core::mem::replace(self, Self::linear()); }
            // Move owners, never clone them. Keeping holes relative to the
            // original base preserves both sparse discards and COW identity.
            let split = vpn.0 - *base;
            let mut tail = Vec::new();
            if tail.try_reserve_exact(slots.len() - split).is_ok() {
                tail.extend(slots.drain(split..));
                let count = tail.iter().filter(|slot| slot.is_some()).count();
                *live -= count;
                return Self::Linear { base: vpn.0, slots: tail, live: count };
            }
        }
        Self::Tree(self.tree().split_off(vpn))
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        if other.is_empty() { return; }
        if self.is_empty() {
            core::mem::swap(self, other);
            return;
        }
        self.detach();
        other.detach();
        // Rejoining adjacent protections should move page owners once.
        // Only append disjoint arrays. Large gaps, overlap or allocation
        // pressure keep the tree's normal merge and replacement semantics.
        if let (Self::Linear { base, slots, live },
                Self::Linear { base: right, slots: tail, live: count }) = (&mut *self, &mut *other) {
            let start = right.wrapping_sub(*base);
            if start >= slots.len() && start <= MAX_SLOTS - tail.len()
                && (start == slots.len() || start <= (*live + 1) * 16)
                && slots.try_reserve_exact(start + tail.len() - slots.len()).is_ok()
            {
                slots.resize_with(start, || None);
                slots.append(tail);
                *live += core::mem::take(count);
                return;
            }
        }
        self.tree().append(other.tree());
    }

    pub(super) fn into_entries(mut self) -> Tree {
        self.detach();
        if matches!(self, Self::Linear { .. }) { self.promote(); }
        let Self::Tree(tree) = self else { unreachable!() };
        tree
    }

    #[inline]
    pub(super) fn range(&self, r: Range<Vpn>) -> impl Iterator<Item = (Vpn, &Frame)> {
        let (start, slice, tree) = match self.view() {
            Self::Linear { base, slots, .. } => {
                let lo = r.start.0.saturating_sub(*base).min(slots.len());
                let hi = r.end.0.saturating_sub(*base).min(slots.len());
                (base + lo, &slots[lo..hi], None)
            }
            Self::Tree(t) => (0, &[][..], Some(t.range(r))),
            Self::Frozen(_) => unreachable!(),
        };
        slice.iter().enumerate().filter_map(move |(i, f)| Some((Vpn(start + i), f.as_ref()?)))
            .chain(tree.into_iter().flatten().map(|(&v, f)| (v, f)))
    }

    #[inline]
    pub(super) fn range_mut(&mut self, r: Range<Vpn>) -> impl Iterator<Item = (Vpn, &mut Frame)> {
        self.detach();
        let (start, slice, tree) = match self {
            Self::Linear { base, slots, .. } => {
                let lo = r.start.0.saturating_sub(*base).min(slots.len());
                let hi = r.end.0.saturating_sub(*base).min(slots.len());
                (*base + lo, &mut slots[lo..hi], None)
            }
            Self::Tree(t) => (0, &mut [][..], Some(t.range_mut(r))),
            Self::Frozen(_) => unreachable!(),
        };
        slice.iter_mut().enumerate().filter_map(move |(i, f)| Some((Vpn(start + i), f.as_mut()?)))
            .chain(tree.into_iter().flatten().map(|(&v, f)| (v, f)))
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = (Vpn, &Frame)> {
        self.range(Vpn(0)..Vpn(usize::MAX))
    }

    #[inline]
    pub(super) fn keys(&self) -> impl Iterator<Item = Vpn> + '_ {
        let (base, slots, keys) = match self.view() {
            Self::Linear { base, slots, .. } => (*base, slots.as_slice(), None),
            Self::Tree(t) => (0, &[][..], Some(t.keys())),
            Self::Frozen(_) => unreachable!(),
        };
        slots.iter().enumerate().filter_map(move |(i, f)| f.as_ref().map(|_| Vpn(base + i)))
            .chain(keys.into_iter().flatten().copied())
    }
}
