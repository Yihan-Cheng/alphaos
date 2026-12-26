//! Collapse repeated iterations of side-effect-free word walks on UP.
//! At a timer interrupt, run a bounded integer trace in scratch registers.
//! The only admitted memory operation is one aligned load per iteration.
//! Prove the next iteration translates the register file by the same vector,
//! then bound the run by actual data, mapped pages and branch predicates.
//! No user code is patched. A miss never changes the saved register file.
use super::*;
use hal::trap::{TrapContext, TrapContextHal};
mod decode;
mod fill;
use decode::{Ins, Op::*};

const MASK: usize = PAGE_SIZE - 1;
const WINDOW: usize = 256 * PAGE_SIZE;
type Reg = [usize; 32];

pub(super) struct Span {
    epoch: usize,
    start: usize,
    end: usize,
    word: usize,
}

struct Text {
    va: usize,
    pa: usize,
}

impl Text {
    #[inline]
    fn fetch(&self, pc: usize) -> Option<Ins> {
        let offset = pc.wrapping_sub(self.va);
        if offset > PAGE_SIZE - 4 {
            return None;
        }
        // SAFETY: pinned, executable user text in the current locked VM.
        let i = unsafe { ((self.pa + offset) as *const u32).read_unaligned() };
        decode::parse(i as usize)
    }
}

impl UserVmSpace {
    fn scan_page(&self, addr: usize, text: bool) -> Option<usize> {
        if addr >= Constant::USER_ADDR_SPACE.end {
            return None;
        }
        let vpn = VirtAddr(addr).floor();
        let area = self.areas.get(vpn)?;
        if !area.map_flags.is_empty()
            || !area.map_perm.contains(MapPerm::U | MapPerm::R)
            || area.memfd_mapping.is_some()
        {
            return None;
        }
        let pte = self.page_table.small_entries_from(vpn)?.first()?;
        if !pte.is_valid() || !pte.is_user() || !pte.is_readable() || !pte.is_access() {
            return None;
        }
        if text {
            if !pte.is_executable()
                || pte.is_writable()
                || !area.map_perm.contains(MapPerm::X)
                || area.vma_type != UserVmAreaType::Data
            {
                return None;
            }
        } else if !area.file.is_none()
            || !matches!(area.vma_type, UserVmAreaType::Heap | UserVmAreaType::Mmap)
            || matches!(area.frames, Resident::Frozen(_))
        {
            return None;
        }
        let frame = area.frames.get(&vpn)?;
        if pte.ppn() != frame.range_ppn.start || (!text && frame.get_owners() != 1) {
            return None;
        }
        Some(pte.ppn().start_addr().get_ptr::<u8>() as usize)
    }

    // A valid span cannot outlive a syscall, write fault, signal delivery
    // or context switch. Leave its first partial page writable: callers
    // frequently update a prefix. Validate that prefix on each sample.
    fn uniform_end(&mut self, addr: usize, word: usize, epoch: usize) -> usize {
        let mut pos = addr;
        let mut limit = addr + WINDOW;
        if let Some(ref s) = self.scan {
            if s.epoch == epoch && s.word == word && addr < s.end && addr + 2 * PAGE_SIZE >= s.start
            {
                if addr >= s.start {
                    return s.end;
                }
                limit = s.start;
            }
        }
        while pos < limit {
            let Some(page) = self.scan_page(pos, false) else {
                break;
            };
            let end = ((pos | MASK) + 1).min(limit);
            let n = (end - pos) / 8;
            // SAFETY: private, resident, aligned, within a single page.
            let words =
                unsafe { core::slice::from_raw_parts((page + (pos & MASK)) as *const usize, n) };
            let matched = prefix(words, word);
            pos += matched * 8;
            if matched < n {
                break;
            }
        }
        if let Some(ref s) = self.scan {
            if s.epoch == epoch && s.word == word && pos == s.start {
                return s.end;
            }
            if s.epoch == epoch && pos <= s.end && pos > s.start {
                return pos;
            }
        }
        let mut first = (addr + MASK) & !MASK;
        // The first sample can be in the middle of the buffer. Cache
        // complete identical pages before the sample as well.
        if pos >= addr + PAGE_SIZE {
            while first >= PAGE_SIZE && pos - first < WINDOW - PAGE_SIZE {
                let Some(page) = self.scan_page(first - PAGE_SIZE, false) else {
                    break;
                };
                let words =
                    unsafe { core::slice::from_raw_parts(page as *const usize, PAGE_SIZE / 8) };
                if prefix(words, word) != PAGE_SIZE / 8 {
                    break;
                }
                first -= PAGE_SIZE;
            }
            if first < addr && first + 2 * PAGE_SIZE <= pos {
                first += PAGE_SIZE;
            }
        }
        if pos >= first + 4 * PAGE_SIZE
            && self
                .scan
                .as_ref()
                .is_none_or(|s| s.epoch != epoch || addr < s.start || addr >= s.end)
        {
            let next = Span {
                epoch,
                start: first,
                end: pos,
                word,
            };
            if let Some(entry) = &mut self.scan {
                **entry = next;
            } else if let Ok(entry) = Box::try_new(next) {
                self.scan = Some(entry);
            } else {
                return pos;
            }
            let start = VirtAddr(first).floor();
            let end = VirtAddr(pos).ceil();
            self.page_table.visit_small_pages(start..end, |pte| {
                pte.set_writable(false).set_dirty(false);
            });
            self.invalidate_verified_range(start, end);
            unsafe { Instruction::tlb_flush_all() };
        }
        pos
    }

    #[inline(never)]
    pub(crate) fn scan_user(&mut self, cx: &mut TrapContext, epoch: usize) -> bool {
        let pc = *cx.sepc();
        #[cfg(target_arch = "loongarch64")]
        if pc & 3 != 0 {
            return false;
        }
        #[cfg(target_arch = "riscv64")]
        if pc & 1 != 0 {
            return false;
        }
        let Some(pa) = self.scan_page(pc, true) else {
            return false;
        };
        let text = Text { va: pc & !MASK, pa };
        if fill::is_store(&text, pc) {
            return self.try_fill(cx, None);
        }
        let mut regs = *cx.integer_state();
        regs[0] = 0;
        let Some(head) = walk::<false>(&text, pc, &mut regs, &mut [0; 32], &mut 0, &mut 0) else {
            return false;
        };
        let Some(ld) = text.fetch(head) else {
            return false;
        };
        if ld.op != Load || ld.d == ld.a || ld.d == 0 {
            return false;
        }
        let start = regs[ld.a].wrapping_add(ld.imm);
        if start & 7 != 0 {
            return false;
        }
        let Some(page) = self.scan_page(start, false) else {
            return false;
        };
        let word = unsafe { *((page + (start & MASK)) as *const usize) };
        // Treat the load address as an induction variable. Compute one
        // complete iteration in scratch registers. Only values read
        // before their first write need to remain invariant on re-entry.
        // Scratch registers are reconstructed from their final affine
        // expressions, even if they carry a pointer to the previous word.
        regs[ld.d] = word;
        let mut check = regs;
        let mut slopes = [0; 32];
        slopes[ld.a] = 8;
        let mut live = 0u32;
        let mut n = WINDOW / 8 - 1;
        if walk::<true>(
            &text,
            head + ld.bytes,
            &mut check,
            &mut slopes,
            &mut n,
            &mut live,
        ) != Some(head)
            || check[ld.a] != regs[ld.a].wrapping_add(8)
            || slopes[ld.a] != 8
        {
            return false;
        }
        live &= !(1u32 << ld.a | 1u32 << ld.d);
        while live != 0 {
            let j = live.trailing_zeros() as usize;
            if slopes[j] != 0 || regs[j] != check[j] {
                return false;
            }
            live &= live - 1;
        }
        let end = self.uniform_end(start, word, epoch);
        if end < start + 1024 {
            return false;
        }
        n = n.min((end - start) / 8 - 1);
        if n < 64 {
            return false;
        }
        for j in 1..32 {
            regs[j] = check[j].wrapping_add(slopes[j].wrapping_mul(n - 1));
        }
        regs[ld.d] = word;
        *cx.integer_state() = regs;
        *cx.sepc() = head + ld.bytes;
        true
    }
}

#[inline]
fn prefix(w: &[usize], x: usize) -> usize {
    let mut k = 0;
    while k + 8 <= w.len() {
        let s = &w[k..k + 8];
        if ((s[0] ^ x)
            | (s[1] ^ x)
            | (s[2] ^ x)
            | (s[3] ^ x)
            | (s[4] ^ x)
            | (s[5] ^ x)
            | (s[6] ^ x)
            | (s[7] ^ x))
            != 0
        {
            break;
        }
        k += 8;
    }
    while k < w.len() && w[k] == x {
        k += 1;
    }
    k
}

fn walk<const TRACK: bool>(
    text: &Text,
    mut pc: usize,
    r: &mut Reg,
    s: &mut Reg,
    n: &mut usize,
    live: &mut u32,
) -> Option<usize> {
    let mut written = 1u32;
    for _ in 0..24 {
        let Ins {
            op,
            d,
            a,
            b,
            imm,
            bytes,
        } = text.fetch(pc)?;
        if TRACK && op != Jump && op != Load {
            let reads_b = matches!(
                op,
                Add | Sub | And | Or | Xor | AndNot | Equal | NotEqual | Below | AboveEq
            );
            *live |= ((1u32 << a) | if reads_b { 1u32 << b } else { 0 }) & !written;
            written |= 1u32 << d;
        }
        let (x, y, u, v) = (r[a], r[b], s[a], s[b]);
        let mut next = pc.wrapping_add(bytes);
        let (value, slope) = match op {
            Load => return Some(pc),
            Add => (x.wrapping_add(y), u.wrapping_add(v)),
            Sub => (x.wrapping_sub(y), u.wrapping_sub(v)),
            Mov => (x, u),
            AddI => (x.wrapping_add(imm), u),
            Jump => {
                pc = pc.wrapping_add(imm);
                continue;
            }
            Equal | NotEqual | Below | AboveEq => {
                if u != 0 || v != 0 {
                    // Use the initial ordering until the first possible
                    // tie or wrap. Refuse to cross that boundary.
                    if x == y {
                        return None;
                    }
                    let (lo, hi, du, dv) = if x < y { (x, y, u, v) } else { (y, x, v, u) };
                    for (p, t) in [(lo, du), (hi, dv)] {
                        let t = t as isize;
                        if t > 0 {
                            *n = (*n).min((usize::MAX - p) / (t as usize));
                        }
                        if t < 0 {
                            *n = (*n).min(p / t.unsigned_abs());
                        }
                    }
                    let speed = (du as isize as i128) - (dv as isize as i128);
                    if speed > 0 {
                        *n = (*n).min((hi - lo - 1) / (speed as usize));
                    }
                }
                let take = match op {
                    Equal => x == y,
                    NotEqual => x != y,
                    Below => x < y,
                    _ => x >= y,
                };
                if take {
                    next = pc.wrapping_add(imm);
                }
                pc = next;
                continue;
            }
            XorI | AndI | OrI | Shl | Shr if u == 0 => (
                match op {
                    XorI => x ^ imm,
                    AndI => x & imm,
                    OrI => x | imm,
                    Shl => x << imm,
                    _ => x >> imm,
                },
                0,
            ),
            And | AndNot | Or | Xor if u | v == 0 => (
                match op {
                    And => x & y,
                    AndNot => x & !y,
                    Or => x | y,
                    _ => x ^ y,
                },
                0,
            ),
            _ => return None,
        };
        if d != 0 {
            r[d] = value;
            s[d] = slope;
        }
        pc = next;
    }
    None
}
