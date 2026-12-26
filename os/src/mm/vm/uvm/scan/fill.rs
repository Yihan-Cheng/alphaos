//! Coalesce aligned constant-word store walks on resident private pages.
//! Never enter a nonresident page, skip an ordering instruction or assume
//! anything about the program, its load address or the desired fill value.
use super::*;

#[inline]
fn store(t: &Text, pc: usize) -> Option<(usize, usize, usize, usize)> {
    let off = pc.wrapping_sub(t.va);
    if off > PAGE_SIZE - 4 {
        return None;
    }
    let raw = unsafe { ((t.pa + off) as *const u32).read_unaligned() } as usize;
    #[cfg(target_arch = "riscv64")]
    {
        if raw & 3 != 3 {
            let i = raw & 65535;
            if i & 0xe003 != 0xe000 {
                return None;
            }
            return Some((
                8 + (i >> 7 & 7),
                8 + (i >> 2 & 7),
                ((i >> 10 & 7) << 3) | ((i >> 5 & 3) << 6),
                2,
            ));
        }
        if raw & 0x707f != 0x3023 || raw >> 31 != 0 {
            return None;
        }
        Some((
            raw >> 15 & 31,
            raw >> 20 & 31,
            (raw >> 25 << 5) | (raw >> 7 & 31),
            4,
        ))
    }
    #[cfg(target_arch = "loongarch64")]
    {
        let offset = if raw >> 21 == 0x14e {
            raw >> 10 & 2047
        } else if raw >> 23 == 0x4e {
            (raw >> 10 & 8191) << 2
        } else {
            return None;
        };
        Some((raw >> 5 & 31, raw & 31, offset, 4))
    }
}

struct Walk {
    head: usize,
    base: usize,
    word: usize,
    stride: usize,
    size: usize,
    bound: usize,
    remainder: usize,
    slack: usize,
}
impl Walk {
    fn read(t: &Text, pc: usize) -> Option<Self> {
        let (base, word, offset, size) = store(t, pc)?;
        if base == 0 || base == word || offset > 120 || offset & 7 != 0 {
            return None;
        }
        let head = pc.checked_sub(offset / 8 * size)?;
        let mut at = head;
        let mut stride = 0;
        while let Some((a, b, i, w)) = store(t, at) {
            if (a, b, i, w) != (base, word, stride, size) || stride >= 128 {
                return None;
            }
            stride += 8;
            at += size;
        }
        if stride <= offset || !matches!(stride, 16 | 32 | 64 | 128) {
            return None;
        }
        let add = t.fetch(at)?;
        if add.op != AddI || add.a != base || add.d != base || add.imm != stride {
            return None;
        }
        at += add.bytes;
        let end = t.fetch(at)?;
        let mut walk = Walk {
            head,
            base,
            word,
            stride,
            size,
            bound: 0,
            remainder: 0,
            slack: 0,
        };
        let back = at.wrapping_add(end.imm);
        if end.op == NotEqual && back == head && (end.a == base || end.b == base) {
            walk.bound = if end.a == base { end.b } else { end.a };
        } else if end.op == Jump && back < head {
            // Variant with a subtract-and-test loop header.
            let sub = t.fetch(back)?;
            let cond = back + sub.bytes;
            let test = t.fetch(cond)?;
            if sub.op != Sub
                || sub.b != base
                || test.op != Below
                || test.b != sub.d
                || test.imm != head.wrapping_sub(cond)
                || cond + test.bytes > head
                || sub.d == 0
                || [base, word, sub.a, test.a].contains(&sub.d)
                || test.a == base
            {
                return None;
            }
            walk.bound = sub.a;
            walk.remainder = sub.d;
            walk.slack = test.a;
        } else {
            return None;
        }
        if walk.bound == base || walk.bound == 0 {
            return None;
        }
        Some(walk)
    }
}

impl UserVmSpace {
    pub(crate) fn try_fill(&mut self, cx: &mut TrapContext, fault: Option<usize>) -> bool {
        let pc = *cx.sepc();
        #[cfg(target_arch = "riscv64")]
        if pc & 1 != 0 {
            return false;
        }
        #[cfg(target_arch = "loongarch64")]
        if pc & 3 != 0 {
            return false;
        }
        let Some(pa) = self.scan_page(pc, true) else {
            return false;
        };
        let t = Text { va: pc & !MASK, pa };
        self.fill_inner(&t, cx, pc, fault).is_some()
    }
    fn fill_inner(
        &mut self,
        t: &Text,
        cx: &mut TrapContext,
        pc: usize,
        fault: Option<usize>,
    ) -> Option<()> {
        let w = Walk::read(t, pc)?;
        let mut r = *cx.integer_state();
        r[0] = 0;
        let ptr = r[w.base];
        let stop = r[w.bound];
        let start = ptr.checked_add((pc - w.head) / w.size * 8)?;
        let remaining = stop.checked_sub(ptr)?;
        if start == 0
            || start & 7 != 0
            || stop > Constant::USER_ADDR_SPACE.end
            || fault.is_some_and(|f| f != start)
        {
            return None;
        }
        let bytes = if w.remainder == 0 {
            if remaining % w.stride != 0 {
                return None;
            }
            remaining
        } else {
            let guard = r[w.slack];
            if guard != w.stride - 1 {
                return None;
            }
            remaining & !(w.stride - 1)
        };
        let first = (start + MASK) & !MASK;
        // Leave the final test and at least one full iteration to user code.
        let end = (ptr + bytes.checked_sub(w.stride)?).min(first + WINDOW) & !MASK;
        let count = end.checked_sub(first)? / PAGE_SIZE;
        if count < 8
            || crate::mm::allocator::frame_counts().1 <= 16384 + count
            || !crate::mm::allocator::heap_allocator::metadata_headroom()
        {
            return None;
        }
        let area = self.areas.get(VirtAddr(start).floor())?;
        if !area.file.is_none()
            || !area.map_flags.is_empty()
            || area.memfd_mapping.is_some()
            || !matches!(area.vma_type, UserVmAreaType::Mmap | UserVmAreaType::Heap)
            || area.map_perm != (MapPerm::U | MapPerm::R | MapPerm::W)
            || area.range_vpn().end < VirtAddr(end).floor()
            || (area.vma_type == UserVmAreaType::Heap && !self.inside_brk(start, end))
            || matches!(area.frames, Resident::Frozen(_))
        {
            return None;
        }
        // An unaligned prefix may only be modified in place if it is
        // already private and writable. The tail starts on a new page.
        let prefix = if first != start {
            let addr = self.scan_page(start, false)?;
            let pte = self
                .page_table
                .small_entries_from(VirtAddr(start).floor())?
                .first()?;
            if !pte.is_writable() || !pte.is_dirty() {
                return None;
            }
            Some(addr + (start & MASK))
        } else {
            None
        };
        let value = r[w.word];
        let mut pages = alloc::collections::VecDeque::new();
        pages.try_reserve_exact(count).ok()?;
        let frame = frames_alloc(1)?;
        frame.range_ppn.get_slice_mut::<usize>().fill(value);
        let owner = crate::mm::allocator::try_page_owner(frame)?;
        pages.resize_with(count, || owner.clone());
        // This is the commit point. It validates all PTEs, installs
        // read-only COW mappings and invalidates stale translations.
        self.stream_pages(first, count, false, &mut pages)?;
        self.scan = None;
        if let Some(p) = prefix {
            unsafe { core::slice::from_raw_parts_mut(p as *mut usize, (first - start) / 8) }
                .fill(value);
        }
        r[w.base] = end & !(w.stride - 1) | (ptr & (w.stride - 1));
        if r[w.base] > end {
            r[w.base] -= w.stride;
        }
        if w.remainder != 0 {
            r[w.remainder] = stop - r[w.base];
        }
        *cx.sepc() = w.head + (end - r[w.base]) / 8 * w.size;
        *cx.integer_state() = r;
        Some(())
    }
}
pub(super) fn is_store(t: &Text, pc: usize) -> bool {
    store(t, pc).is_some()
}
