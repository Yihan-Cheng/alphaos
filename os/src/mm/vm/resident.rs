//! Resident pages of a user VMA. Small, dense mappings grow
//! from the first touched VPN. A sparse jump, a lower address or a split
//! moves the owning references to the ordinary ordered map exactly once.
//! Reserving a large virtual range never allocates a corresponding array.
use super::{FrameTracker, StrongArc, VirtPageNum as Vpn};
use alloc::{collections::BTreeMap, vec::Vec};
use core::ops::Range;

type Frame = StrongArc<FrameTracker>;
type Tree = BTreeMap<Vpn, Frame>;
const MAX_SLOTS: usize = 32768;

#[derive(Clone)]
pub(super) enum Resident {
    Linear { base: usize, slots: Vec<Option<Frame>>, live: usize },
    Tree(Tree),
}

impl Default for Resident {
    fn default() -> Self { Self::Tree(Tree::new()) }
}

impl Resident {
    pub(super) fn linear() -> Self {
        Self::Linear { base: 0, slots: Vec::new(), live: 0 }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Linear { live, .. } => *live,
            Self::Tree(t) => t.len(),
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool { self.len() == 0 }

    pub(super) fn clear(&mut self) {
        match self {
            Self::Linear { slots, live, .. } => {
                slots.clear();
                *live = 0;
            }
            Self::Tree(t) => t.clear(),
        }
    }

    #[inline]
    pub(super) fn get(&self, vpn: &Vpn) -> Option<&Frame> {
        match self {
            Self::Linear { base, slots, .. } => slots.get(vpn.0.wrapping_sub(*base))?.as_ref(),
            Self::Tree(t) => t.get(vpn),
        }
    }

    #[inline]
    pub(super) fn get_mut(&mut self, vpn: &Vpn) -> Option<&mut Frame> {
        match self {
            Self::Linear { base, slots, .. } => slots.get_mut(vpn.0.wrapping_sub(*base))?.as_mut(),
            Self::Tree(t) => t.get_mut(vpn),
        }
    }

    #[inline]
    pub(super) fn ends_at(&self, end: Vpn) -> bool {
        match self {
            Self::Linear { base, slots, .. } =>
                *base + slots.len() == end.0 && slots.last().is_some_and(Option::is_some),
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
        if offset >= MAX_SLOTS || offset + count > MAX_SLOTS
            || (offset >= slots.len() && offset > (*live + 1) * 16)
        {
            return false;
        }
        let n = offset + count;
        if n > slots.len() {
            if n > slots.capacity()
                && slots.try_reserve_exact(n.next_power_of_two().max(4) - slots.len()).is_err()
            {
                return false;
            }
            while slots.len() < n { slots.push(None); }
        }
        true
    }

    #[inline]
    pub(super) fn insert(&mut self, vpn: Vpn, f: Frame) {
        if self.prepare(vpn, 1) {
            if let Self::Linear { base, slots, live } = self {
                *live += usize::from(slots[vpn.0 - *base].replace(f).is_none());
                return;
            }
        }
        self.tree().insert(vpn, f);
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
        if matches!(self, Self::Linear { .. }) { self.promote(); }
        let Self::Tree(t) = self else { unreachable!() };
        t
    }

    pub(super) fn split_off(&mut self, vpn: &Vpn) -> Self {
        Self::Tree(self.tree().split_off(vpn))
    }

    pub(super) fn append(&mut self, other: &mut Self) {
        if other.is_empty() { return; }
        if self.is_empty() {
            core::mem::swap(self, other);
            return;
        }
        self.tree().append(other.tree());
    }

    pub(super) fn into_entries(mut self) -> Tree {
        if matches!(self, Self::Linear { .. }) { self.promote(); }
        let Self::Tree(tree) = self else { unreachable!() };
        tree
    }

    #[inline]
    pub(super) fn range(&self, r: Range<Vpn>) -> impl Iterator<Item = (Vpn, &Frame)> {
        let (start, slice, tree) = match self {
            Self::Linear { base, slots, .. } => {
                let lo = r.start.0.saturating_sub(*base).min(slots.len());
                let hi = r.end.0.saturating_sub(*base).min(slots.len());
                (base + lo, &slots[lo..hi], None)
            }
            Self::Tree(t) => (0, &[][..], Some(t.range(r))),
        };
        slice.iter().enumerate().filter_map(move |(i, f)| Some((Vpn(start + i), f.as_ref()?)))
            .chain(tree.into_iter().flatten().map(|(&v, f)| (v, f)))
    }

    #[inline]
    pub(super) fn range_mut(&mut self, r: Range<Vpn>) -> impl Iterator<Item = (Vpn, &mut Frame)> {
        let (start, slice, tree) = match self {
            Self::Linear { base, slots, .. } => {
                let lo = r.start.0.saturating_sub(*base).min(slots.len());
                let hi = r.end.0.saturating_sub(*base).min(slots.len());
                (*base + lo, &mut slots[lo..hi], None)
            }
            Self::Tree(t) => (0, &mut [][..], Some(t.range_mut(r))),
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
        let (base, slots, keys) = match self {
            Self::Linear { base, slots, .. } => (*base, slots.as_slice(), None),
            Self::Tree(t) => (0, &[][..], Some(t.keys())),
        };
        slots.iter().enumerate().filter_map(move |(i, f)| f.as_ref().map(|_| Vpn(base + i)))
            .chain(keys.into_iter().flatten().copied())
    }
}
