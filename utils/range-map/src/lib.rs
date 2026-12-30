// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! Adapted from MankorOS

#![no_std]
#![no_main]
#![feature(map_try_insert)]
#![feature(btree_cursors)]
#![feature(allocator_api)]
#![feature(btreemap_alloc)]

use alloc::{alloc::{Allocator, Global}, collections::BTreeMap};
use core::ops::{Add, Range};

extern crate alloc;

#[derive(Clone, Debug)]
struct Node<U, V> {
    pub end: U,
    pub value: V,
}

/// A range map that stores range as key.
///
/// # Panic
///
/// Range is clipped or range is empty.
#[derive(Clone)]
pub struct RangeMap<U: Ord + Copy + Add<usize>, V, A: Allocator + Clone = Global>(BTreeMap<U, Node<U, V>, A>);

impl<U: Ord + Copy + Add<usize, Output = U>, V> RangeMap<U, V, Global> {
    pub const fn new() -> Self {
        Self(BTreeMap::new())
    }
}

impl<U: Ord + Copy + Add<usize, Output = U>, V, A: Allocator + Clone> RangeMap<U, V, A> {
    pub const fn new_in(alloc: A) -> Self {
        Self(BTreeMap::new_in(alloc))
    }

    pub fn try_insert(&mut self, range: Range<U>, value: V) -> Result<&mut V, V> {
        debug_assert!(!range.is_empty());
        if let Some((_xstart, Node { end: xend, .. })) = self.0.range(..range.end).next_back() {
            // if this happens:
            // xstart.......xend
            //        start.........end
            if *xend > range.start {
                return Err(value);
            }
        }
        let start = range.start;
        let end = range.end;
        let node = self.0.try_insert(start, Node { end, value }).ok().unwrap();
        Ok(&mut node.value)
    }

    /// Check both neighbours and insert at the same gap. Use this when
    /// the caller needs only success, not a reference to the new value.
    pub fn insert_disjoint(&mut self, range: Range<U>, value: V) -> Result<(), V> {
        self.insert_disjoint_with(range, value, |_| {})
    }

    /// Append a sorted sequence using one cursor. Reject an empty or
    /// overlapping interval and leave the successfully appended prefix.
    #[inline]
    pub fn append_sorted(
        &mut self, ranges: impl IntoIterator<Item = (Range<U>, V)>,
    ) -> Result<(), V> {
        let mut tail = self.0.upper_bound_mut::<U>(core::ops::Bound::Unbounded);
        let mut end = tail.peek_prev().map(|(_, node)| node.end);
        for (range, value) in ranges {
            if range.start >= range.end || end.is_some_and(|prev| prev > range.start) {
                return Err(value);
            }
            // insert_before advances the cursor past the inserted key.
            tail.insert_before(range.start, Node { end: range.end, value }).unwrap();
            end = Some(range.end);
        }
        Ok(())
    }

    /// Check the gap, publish the new interval and initialize its
    /// value without a second search. No callback on a collision.
    pub fn insert_disjoint_with(
        &mut self, range: Range<U>, value: V, initialize: impl FnOnce(&mut V),
    ) -> Result<(), V> {
        if range.start >= range.end { return Err(value); }
        let mut gap = self.0.lower_bound_mut(core::ops::Bound::Included(&range.start));
        if gap.peek_prev().is_some_and(|(_, node)| node.end > range.start)
            || gap.peek_next().is_some_and(|(&next, _)| next < range.end) {
            return Err(value);
        }
        gap.insert_before(range.start, Node { end: range.end, value }).unwrap();
        // insert_before leaves the cursor immediately after the new key.
        let (_, node) = gap.peek_prev().unwrap();
        initialize(&mut node.value);
        Ok(())
    }

    /// Find range which satisfies that `key` is in [start, end).
    pub fn get(&self, key: U) -> Option<&V> {
        let (_, Node { end, value }) = self.0.upper_bound(core::ops::Bound::Included(&key)).peek_prev()?;
        if *end > key {
            return Some(value);
        }
        None
    }

    /// Visit only the predecessor of the first start greater than key.
    /// The callback cannot retain a borrow into the mutable cursor.
    #[inline(always)]
    pub fn with_containing_mut<R>(&mut self, key: U, f: impl FnOnce(&mut V) -> R) -> Option<R> {
        let mut cursor = self.0.upper_bound_mut(core::ops::Bound::Included(&key));
        let (_, node) = cursor.peek_prev()?;
        if key >= node.end { return None; }
        Some(f(&mut node.value))
    }

    /// Find range which satisfies that `key` is in [start, end).
    pub fn get_mut(&mut self, key: U) -> Option<&mut V> {
        let (_, Node { end, value }) = self.0.range_mut(..=key).next_back()?;
        if *end > key {
            return Some(value);
        }
        None
    }

    /// Find range which satisfies that `key` is in [start, end).
    pub fn get_key_value(&self, key: U) -> Option<(Range<U>, &V)> {
        let (&start, Node { end, value }) = self.0.upper_bound(core::ops::Bound::Included(&key)).peek_prev()?;
        if *end > key {
            return Some((start..*end, value));
        }
        None
    }

    /// Find range which satisfies that `key` is in [start, end).
    pub fn get_key_value_mut(&mut self, key: U) -> Option<(Range<U>, &mut V)> {
        let (&start, Node { end, value }) = self.0.range_mut(..=key).next_back()?;
        if *end > key {
            return Some((start..*end, value));
        }
        None
    }

    /// Find a free range in [start, end).
    pub fn find_free_range(&self, range: Range<U>, size: usize) -> Option<Range<U>> {
        debug_assert!(!range.is_empty());
        debug_assert!(size != 0);
        let mut start = range.start;
        if start + size > range.end {
            return None;
        }
        if let Some((&n_start, node)) = self.0.range(..=start).next_back() {
            if node.end > start {
                // if node satisfies n_start <= start < n_end
                start = start.min(n_start);
            }
        }
        let mut last_end = start;
        for (&n_start, node) in self.0.range(start..range.end) {
            if last_end + size <= n_start {
                break;
            }
            if node.end + size > range.end {
                return None;
            }
            last_end = node.end;
        }
        debug_assert!(last_end + size <= range.end);
        Some(last_end..(last_end + size))
    }

    /// Check whether range is free.
    pub fn is_range_free(&self, range: Range<U>) -> Result<(), ()> {
        if range.is_empty() {
            return Err(());
        }
        if let Some((_, node)) = self.0.range(..=range.start).next_back() {
            if node.end > range.start {
                return Err(());
            }
        }
        if self.0.range(range).next().is_some() {
            return Err(());
        }
        Ok(())
    }

    /// Return the value whose key is a range that contains the `range` passed
    /// in.
    pub fn range_contain(&self, range: Range<U>) -> Option<&V> {
        let (_, Node { end, value }) = self.0.range(..=range.start).next_back()?;
        if *end >= range.end {
            return Some(value);
        }
        None
    }

    /// Return the key and value whose key is a range that contains the `range` passed
    /// in.
    pub fn range_contain_key_value(&self, range: Range<U>) -> Option<(Range<U>, &V)> {
        let (start, Node { end, value }) = self.0.range(..=range.start).next_back()?;
        if *end >= range.end {
            return Some((*start..*end, value));
        }
        None
    }

    /// Return the mut value whose key has a range that contains the `range`
    /// passed in.
    pub fn range_contain_mut(&mut self, range: Range<U>) -> Option<&mut V> {
        let (_, Node { end, value }) = self.0.range_mut(..=range.start).next_back()?;
        if *end >= range.end {
            return Some(value);
        }
        None
    }

    /// Return the key and mut value whose key has a range that contains the `range`
    /// passed in.
    pub fn range_contain_key_value_mut(&mut self, range: Range<U>) -> Option<(Range<U>, &mut V)> {
        let (start, Node { end, value }) = self.0.range_mut(..=range.start).next_back()?;
        if *end >= range.end {
            return Some((*start..*end, value));
        }
        None
    }

    /// Return the value whose key has a range that matches the `range` passed
    /// in.
    pub fn range_match(&self, range: Range<U>) -> Option<&V> {
        let (start, Node { end, value }) = self.0.range(..=range.start).next_back()?;
        if *start == range.start && *end == range.end {
            return Some(value);
        }
        None
    }

    /// Remove a whole interval by start key in one search. A partial
    /// match must remain in the tree for the caller to split.
    pub fn remove_whole(&mut self, start: U, limit: U) -> Option<(U, V)> {
        use alloc::collections::btree_map::Entry;
        match self.0.entry(start) {
            Entry::Occupied(entry) if entry.get().end <= limit => {
                let node = entry.remove();
                Some((node.end, node.value))
            }
            _ => None,
        }
    }

    /// Force remove by specify a range.
    ///
    /// # Panic
    ///
    /// Panic if the range is not exactly match.
    pub fn force_remove_one(&mut self, range: Range<U>) -> V {
        let Node { end: n_end, value } = self.0.remove(&range.start).unwrap();
        assert!(n_end == range.end);
        value
    }

    /// Split an interior suffix in one descent. The cursor after the
    /// covering interval is also the gap for inserting the suffix. Report
    /// whether there is a contiguous right neighbor to consider for merging.
    pub fn split_suffix_if(
        &mut self, suffix: Range<U>, accepts: impl FnOnce(&V) -> bool,
        split: impl FnOnce(&mut V) -> V, initialize: impl FnOnce(&mut V),
    ) -> Option<bool> {
        if suffix.start >= suffix.end { return None; }
        let mut gap = self.0.lower_bound_mut(core::ops::Bound::Included(&suffix.start));
        let (&start, node) = gap.peek_prev()?;
        if start >= suffix.start || node.end != suffix.end || !accepts(&node.value) {
            return None;
        }
        let right = split(&mut node.value);
        node.end = suffix.start;
        let adjacent = gap.peek_next().is_some_and(|(&key, _)| key == suffix.end);
        gap.insert_before(suffix.start, Node { end: suffix.end, value: right }).unwrap();
        let (_, inserted) = gap.peek_prev().unwrap();
        initialize(&mut inserted.value);
        Some(adjacent)
    }

    /// Only the last key below new_end can own the former tail if the
    /// extension is collision-free. The reference stays inside the cursor.
    #[inline(always)]
    pub fn grow_tail_with(
        &mut self, old_end: U, new_end: U, accepts: impl FnOnce(&V) -> bool,
        changed: impl FnOnce(&mut V),
    ) -> bool {
        if new_end <= old_end { return false; }
        let mut gap = self.0.lower_bound_mut(core::ops::Bound::Included(&new_end));
        let Some((_, node)) = gap.peek_prev() else { return false };
        if node.end != old_end || !accepts(&node.value) { return false; }
        node.end = new_end;
        changed(&mut node.value);
        true
    }

    /// Grow the segment ending at old_end with one lookup. A conflicting
    /// segment would be the last one starting before new_end and could
    /// not end at old_end. Test the owner before committing the growth.
    #[inline]
    pub fn grow_tail(&mut self, old_end: U, new_end: U, accepts: impl FnOnce(&V) -> bool) -> Option<&mut V> {
        if old_end >= new_end { return None; }
        let (_, node) = self.0.range_mut(..new_end).next_back()?;
        if node.end != old_end || !accepts(&node.value) { return None; }
        node.end = new_end;
        Some(&mut node.value)
    }

    /// Grow an existing segment at its upper end. Reject missing
    /// starts, non-growth and collisions without modifying the map.
    pub fn extend_back(&mut self, range: Range<U>) -> Result<&mut V, ()> {
        // Ranges never overlap. The last start before the proposed end
        // must be the segment being extended. An adjacent start at the
        // new end is allowed. Use the same lookup to perform the update.
        let (&start, node) = self.0.range_mut(..range.end).next_back().ok_or(())?;
        if start != range.start || range.end <= node.end {
            return Err(());
        }
        node.end = range.end;
        Ok(&mut node.value)
    }

    /// Reduce a segment backwards. Return the range reduced when success, or
    /// error when fail.
    ///
    /// Will automatically remove the range when its length becomes zero.
    ///
    /// # Panic
    ///
    /// The segment pointed by `start` must exist.
    pub fn reduce_back(&mut self, range: Range<U>) -> Result<(), ()> {
        let node = self.0.get_mut(&range.start).unwrap();
        let _node_end = node.end;
        if range.start <= range.end && range.end < node.end {
            if range.start == range.end {
                self.0.remove(&range.start).unwrap();
            } else {
                node.end = range.end;
            }
            Ok(())
        } else {
            Err(())
        }
    }

    pub fn range_intersect(&self, range: Range<U>) -> Option<&V> {
        if let Some((_, Node { end, value })) = self.0.range(..range.end).next_back() {
            if *end > range.start {
                return Some(value);
            }
        }
        None
    }

    pub fn range_intersect_key_value(&self, range: Range<U>) -> Option<(Range<U>, &V)> {
        if let Some((start, Node { end, value })) = self.0.range(..range.end).next_back() {
            if *end > range.start {
                return Some((*start..*end, value));
            }
        }
        None
    }

    pub fn range_intersect_mut(&mut self, range: Range<U>) -> Option<&mut V> {
        if let Some((_, Node { end, value })) = self.0.range_mut(..range.end).next_back() {
            if *end > range.start {
                return Some(value);
            }
        }
        None
    }

    pub fn range_intersect_key_value_mut(&mut self, range: Range<U>) -> Option<(Range<U>, &mut V)> {
        if let Some((start, Node { end, value })) = self.0.range_mut(..range.end).next_back() {
            if *end > range.start {
                return Some((*start..*end, value));
            }
        }
        None
    }

    pub fn iter(&self) -> impl Iterator<Item = (Range<U>, &V)> {
        self.0.iter().map(|(&s, n)| {
            let r = s..n.end;
            (r, &n.value)
        })
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Range<U>, &mut V)> {
        self.0.iter_mut().map(|(&s, n)| {
            let r = s..n.end;
            (r, &mut n.value)
        })
    }

    pub fn range(&self, r: Range<U>) -> impl Iterator<Item = (Range<U>, &V)> {
        self.0.range(r).map(|(&s, n)| {
            let r = s..n.end;
            (r, &n.value)
        })
    }

    pub fn range_mut(&mut self, r: Range<U>) -> impl Iterator<Item = (Range<U>, &mut V)> {
        self.0.range_mut(r).map(|(&s, n)| {
            let r = s..n.end;
            (r, &mut n.value)
        })
    }
}
