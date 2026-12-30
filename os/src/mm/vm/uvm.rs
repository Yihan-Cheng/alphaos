// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
// Design comparison: RocketOS 1361ad0 (mapping ranges).
use core::ops::{Deref, DerefMut, Range};

use super::Resident;
use alloc::{boxed::Box, format, string::{String, ToString}, sync::Arc, vec::Vec};
use hal::{addr::{PhysAddr, PhysAddrHal, PhysPageNum, PhysPageNumHal, RangePPNHal, VirtAddr, VirtAddrHal, VirtPageNum, VirtPageNumHal}, allocator::{FrameAllocatorHal, FrameAllocatorTrackerExt}, constant::{Constant, ConstantsHal}, instruction::{Instruction, InstructionHal}, pagetable::{MapPerm, PageLevel, PageTableEntry, PageTableEntryHal, PageTableHal, VpnPageRangeIter}, println, util::smart_point::StrongArc};
use log::info;
use range_map::RangeMap;
use xmas_elf::reader::Reader;

use crate::{config::PAGE_SIZE, fs::{page, utils::FileReader, vfs::{dentry::global_find_dentry, inode::InodeMode, DentryState, File}, OpenFlags}, ipc::sysv::{self, ShmObj}, mm::{allocator::{frames_alloc, FrameAllocator, SlabAllocator}, vm, FrameTracker, PageTable, KVMSPACE}, sync::mutex::{spin_rw_mutex::SpinRwMutex, MutexSupport, SpinNoIrqLock}, syscall::{mm::MmapFlags, SysError, SysResult}, task::utils::{generate_early_auxv, AuxHeader, AT_BASE, AT_CLKTCK, AT_EGID, AT_ENTRY, AT_EUID, AT_FLAGS, AT_GID, AT_HWCAP, AT_NOTELF, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM, AT_PLATFORM, AT_RANDOM, AT_SECURE, AT_UID}, utils::{round_down_to_page, timer::TimerGuard}};

use super::{KernVmArea, KernVmAreaType, KernVmSpaceHal, MapFlags, MaxEndVpn, PageFaultAccessType, StartPoint, UserVmArea, UserVmAreaType, UserVmAreaView, UserVmFile, UserVmSpaceHal};

/// User's VmSpace
pub struct UserVmSpace {
    page_table: PageTable,
    asid: usize,
    // Stack guards are inserted and removed frequently. Keep the range
    // index compact: splits, rotations and removals transfer only a pointer,
    // never a complete VMA with its backing file and resident page owners.
    areas: RangeMap<VirtPageNum, Box<UserVmArea>>,
    brk: Range<VirtAddr>,
    anon_hint: VirtPageNum,
    // Each pattern has an independent limit. No page or pointer is
    // retained after training.
    #[cfg(not(feature = "smp"))]
    anon_first_writes: WriteBudget,
    // Separate first-touch credit for medium anonymous mappings. Small
    // allocation traffic must not populate otherwise untouched arenas.
    #[cfg(not(feature = "smp"))]
    arena_first_writes: WriteBudget,
    // Short-lived stacks often put TLS and the first stack frame at
    // the writable upper end of a guarded anonymous reservation.
    #[cfg(not(feature = "smp"))]
    anon_last_writes: WriteBudget,
    #[cfg(not(feature = "smp"))]
    heap_writes: HeapWrites,
    // Relative offsets only. No page, PTE, VMA or user pointer is retained.
    #[cfg(not(feature = "smp"))]
    anon_patterns: Option<Box<[SparseWrites; 8]>>,
    // Keep guard metadata separate from writable anonymous ranges. A
    // short-lived stack commonly unmaps the guard first. Recycling only
    // that box used to throw away its neighbour's allocated slot array.
    #[cfg(not(feature = "smp"))]
    spare_anon: AnonSpares,
    file_hint: VirtPageNum,
    // Repeated I/O often alternates a read-only path / source with a
    // writable destination. Never use a read hit to authorize a write.
    verified_read: [Range<usize>; 2],
    verified_write: [Range<usize>; 2],
}

// Two bounded LIFOs per VM. Only cleared, anonymous VMA headers and
// small slot arrays survive, never PTEs, frames, file references or
// user data. A fork starts with fresh empty lists and exec drops both.
#[cfg(not(feature = "smp"))]
#[derive(Default)]
struct AnonSpares {
    guard: Vec<Box<UserVmArea>>,
    data: Vec<Box<UserVmArea>>,
}

#[cfg(not(feature = "smp"))]
impl AnonSpares {
    #[inline]
    fn take(&mut self, perm: MapPerm) -> Option<Box<UserVmArea>> {
        if perm == MapPerm::U { self.guard.pop() } else { self.data.pop() }
    }

    // Called only after removing the interval and flushing old
    // translations. Dropping owners here preserves COW and EOF lifetimes.
    #[inline]
    fn recycle(&mut self, mut area: Box<UserVmArea>) {
        if area.vma_type != UserVmAreaType::Mmap || !area.file.is_none()
            || area.memfd_mapping.is_some() || !area.map_flags.is_empty()
            || !matches!(&area.frames, Resident::Linear { slots, .. } if slots.capacity() <= 16)
        {
            return;
        }
        let list = if area.map_perm == MapPerm::U { &mut self.guard } else { &mut self.data };
        // At most 64 headers and 8 KiB of slot storage combined. Failure
        // to cache metadata never prevents a successful munmap.
        if list.len() >= 32 { return; }
        area.frames.clear();
        if list.len() == list.capacity()
            && (!crate::mm::allocator::heap_allocator::metadata_headroom()
                || list.try_reserve(1).is_err())
        {
            return;
        }
        list.push(area);
    }
}

/// Collision-free 10-bit ASID allocator (1..=1023, valid on both RV64 Sv39 and LA64).
/// ASID 0 is reserved for KVMSPACE / fallback when all 1023 ASIDs are simultaneously live.
static ASID_BITMAP: crate::sync::mutex::SpinLock<[u64; 16]> =
    crate::sync::mutex::SpinLock::new([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

fn alloc_asid() -> usize {
    let mut map = ASID_BITMAP.lock();
    for (word_idx, word) in map.iter_mut().enumerate() {
        let free = !*word;
        if free != 0 {
            let bit = free.trailing_zeros() as usize;
            *word |= 1u64 << bit;
            return word_idx * 64 + bit;
        }
    }
    0
}

fn free_asid(asid: usize) {
    if asid == 0 || asid >= 1024 {
        return;
    }
    let mut map = ASID_BITMAP.lock();
    map[asid / 64] &= !(1u64 << (asid % 64));
    drop(map);
    // Invalidate stale TLB entries for this recycled ASID (only on process exit, never on ctx switch).
    unsafe { Instruction::tlb_flush_asid(asid); }
}

impl UserVmSpace {

    pub fn new() -> Self {
        let asid = alloc_asid();
        Self {
            page_table: PageTable::new_in(asid, FrameAllocator),
            asid,
            areas: RangeMap::new(),
            brk: VirtAddr(0)..VirtAddr(0),
            anon_hint: VirtAddr(Constant::USER_SHARE_BEG).floor(),
            #[cfg(not(feature = "smp"))]
            anon_first_writes: WriteBudget::default(),
            #[cfg(not(feature = "smp"))]
            arena_first_writes: WriteBudget::default(),
            #[cfg(not(feature = "smp"))]
            anon_last_writes: WriteBudget::default(),
            #[cfg(not(feature = "smp"))]
            heap_writes: HeapWrites::default(),
            #[cfg(not(feature = "smp"))]
            anon_patterns: None,
            #[cfg(not(feature = "smp"))]
            spare_anon: AnonSpares::default(),
            file_hint: VirtAddr(Constant::USER_FILE_BEG).floor(),
            verified_read: [0..0, 0..0],
            verified_write: [0..0, 0..0],
        }
    }

    #[inline(always)]
    fn invalidate_verified_cache(&mut self) {
        self.verified_read = [0..0, 0..0];
        self.verified_write = [0..0, 0..0];
        #[cfg(not(feature = "smp"))]
        {
            self.heap_writes = HeapWrites::default();
            self.anon_patterns = None;
            self.anon_first_writes = WriteBudget::default();
            self.arena_first_writes = WriteBudget::default();
            self.anon_last_writes = WriteBudget::default();
        }
    }

    // A stack guard or a heap hole must not evict an unrelated I/O
    // buffer. Invalidate a whole cached interval on any overlap, before
    // mutating the first PTE (also covers partially failed operations).
    #[inline]
    fn invalidate_verified_range(&mut self, start: VirtPageNum, end: VirtPageNum) {
        #[cfg(not(feature = "smp"))]
        if start.0 < self.brk.end.ceil().0 && end.0 > self.brk.start.floor().0 {
            self.heap_writes = HeapWrites::default();
        }
        for span in self.verified_read.iter_mut().chain(self.verified_write.iter_mut()) {
            if start.0 < span.end && span.start < end.0 { *span = 0..0; }
        }
    }

    // The last heap VMA is page-granular. Check the live break too:
    // shrinking within the same page does not change the VMA or PTE.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn inside_brk(&self, start: usize, end: usize) -> bool {
        start >= self.brk.start.0 && end <= self.brk.end.0
    }

    // Materialize an entire verified zero range in private anonymous
    // memory. Never alias a mutable file frame. stream_pages validates
    // every old PTE before committing, and holds displaced frames until
    // the ASID invalidation. Writing a byte subsequently takes normal COW.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn receive_zeroes(&mut self, addr: usize, len: usize) -> Option<()> {
        let count = len / PAGE_SIZE;
        if !(4..=32).contains(&count) || (addr | len) % PAGE_SIZE != 0
            || addr == 0 || addr.checked_add(len)? > Constant::USER_ADDR_SPACE.end
        { return None; }
        let area = self.get_area_ref(VirtAddr(addr))?;
        if !area.file.is_none() || !area.map_flags.is_empty() { return None; }
        let start = VirtAddr(addr).floor();
        let end = start + count;
        let zero = &*ZERO_PAGE_ARC;
        // On a repeat read the buffer can already consist solely of the
        // immutable zero page. Validate every translation on this call:
        // a store, remap or permission change must defeat this shortcut.
        // No owners need to be moved or allocated when nothing changes.
        if let Resident::Linear { base, slots, .. } = &area.frames {
            let off = start.0.checked_sub(*base)?;
            let span = slots.get(off..)?.get(..count)?;
            let ppn = zero.range_ppn.start;
            if area.map_perm == (MapPerm::U | MapPerm::R | MapPerm::W)
                && end <= area.range_vpn().end
                && (area.vma_type == UserVmAreaType::Mmap ||
                    (area.vma_type == UserVmAreaType::Heap && self.inside_brk(addr, addr + len)))
            {
                // At most two leaf tables. A 2 MiB boundary must not
                // force a new queue for an otherwise identical mapping.
                let mut next = start;
                let mut rest = span;
                while !rest.is_empty() {
                    let leaf = self.page_table.small_entries_from(next)?;
                    let n = rest.len().min(leaf.len());
                    if !leaf[..n].iter().zip(rest).all(|(pte, slot)|
                        pte.is_valid() && pte.is_user() && pte.is_readable()
                        && !pte.is_writable() && pte.is_cow() && pte.ppn() == ppn
                        && slot.as_ref().is_some_and(|frame| frame.range_ppn.start == ppn))
                    {
                        break;
                    }
                    rest = &rest[n..];
                    next += n;
                }
                if rest.is_empty() { return Some(()); }
            }
        }
        // Do not turn a resident destination into new COW obligations
        // under pressure. A miss uses the normal copying read.
        if !crate::mm::allocator::heap_allocator::metadata_headroom()
            || crate::mm::allocator::frame_counts().1 <= 16384 + count
        { return None; }
        let mut pages = alloc::collections::VecDeque::new();
        pages.try_reserve_exact(count).ok()?;
        pages.resize_with(count, || zero.clone());
        self.stream_pages(addr, count, false, &mut pages)
    }

    /// Share only fully resident, privately owned pages with local
    /// streams. The caller holds the VM lock, has a single VM user, and
    /// reserves the queue before entry. No access fault or sleep here.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn stream_pages(
        &mut self, addr: usize, count: usize, send: bool,
        queue: &mut alloc::collections::VecDeque<StrongArc<FrameTracker>>,
    ) -> Option<()> {
        let start = VirtAddr(addr).floor();
        let end = start + count;
        let area = self.areas.get_mut(start)?;
        let required = MapPerm::U | MapPerm::R | MapPerm::W;
        if !matches!(area.vma_type, UserVmAreaType::Mmap | UserVmAreaType::Heap)
            || (area.vma_type == UserVmAreaType::Heap
                && (addr < self.brk.start.0 || end.start_addr() > self.brk.end))
            || area.map_flags.contains(MapFlags::SHARED)
            || !area.map_perm.contains(required) || area.map_perm.contains(MapPerm::X)
            || matches!(area.file, UserVmFile::Shm(_)) || end > area.range_vpn().end
        {
            return None;
        }
        // A private mapping can still point to the file cache. Only
        // accept writable exclusive frames, or read-only frames marked
        // by this transport. Fork alone never sets that marker.
        // The stream lock hides the reserved tail until return. Pin send
        // frames as they are checked, rolling back just this tail on a miss.
        // No PTE changes until every page has passed validation.
        let old_len = queue.len();
        let mut protect = false;
        let mut same = !send;
        let mut check = |page: VirtPageNum, frame: &StrongArc<FrameTracker>,
                         pte: &PageTableEntry| -> Option<()> {
            if !pte.is_valid() || !pte.is_user() || !pte.is_readable()
                || pte.ppn() != frame.range_ppn.start
            {
                return None;
            }
            if pte.is_writable() {
                if frame.get_owners() != 1 { return None; }
                protect = true;
                same = false;
            } else if !pte.is_cow() {
                return None;
            }
            if send {
                queue.push_back(frame.clone());
            } else if same && queue.get(page.0 - start.0)?.range_ppn.start != frame.range_ppn.start {
                same = false;
            }
            Some(())
        };
        let valid = (|| {
            let mut next = start;
            match &area.frames {
                Resident::Linear { base, slots, .. } => {
                    let offset = start.0.checked_sub(*base)?;
                    let slots = slots.get(offset..)?.get(..count)?;
                    while next < end {
                        let entries = self.page_table.small_entries_from(next)?;
                        for pte in entries.iter().take(end.0 - next.0) {
                            check(next, slots[next.0 - start.0].as_ref()?, pte)?;
                            next += 1;
                        }
                    }
                }
                // Never exchange frames inside a shared resident index.
                Resident::Frozen(_) => return None,
                Resident::Tree(tree) => {
                    let mut frames = tree.range(start..end);
                    while next < end {
                        let entries = self.page_table.small_entries_from(next)?;
                        for pte in entries.iter().take(end.0 - next.0) {
                            let (&vpn, frame) = frames.next()?;
                            if next != vpn { return None; }
                            check(vpn, frame, pte)?;
                            next += 1;
                        }
                    }
                }
            }
            Some(())
        })();
        if valid.is_none() {
            if send { queue.truncate(old_len); }
            return None;
        }
        // A repeated receive of exactly the mapped, still protected
        // frames only consumes the queued references. No stale TLB entry.
        if same { return Some(()); }
        let mut changed = false;
        if send {
            if !protect { return Some(()); }
            self.page_table.visit_small_pages(start..end, |pte| {
                if pte.is_writable() {
                    changed = true;
                    pte.set_writable(false).set_dirty(false).set_cow(true);
                }
            });
        } else {
            // Exchange old references with the queued pages. The queue
            // pins displaced frames through the TLB invalidation below.
            let mut frames = area.frames.range_mut(start..end);
            let mut incoming = queue.iter_mut();
            self.page_table.visit_small_pages(start..end, |pte| {
                let (_, frame) = frames.next().unwrap();
                core::mem::swap(frame, incoming.next().unwrap());
                if pte.ppn() != frame.range_ppn.start || pte.is_writable() {
                    changed = true;
                    pte.set_ppn(frame.range_ppn.start).set_writable(false).set_dirty(false).set_cow(true);
                }
            });
        }
        if changed {
            self.invalidate_verified_range(start, end);
            unsafe {
                if self.asid != 0 { Instruction::tlb_flush_asid(self.asid); }
                else { Instruction::tlb_flush_all(); }
            }
        }
        Some(())
    }

    pub fn enable(&self) {
        if self.page_table.enabled() {
            return;
        }
        unsafe {
            self.get_page_table().enable_low();
            if self.asid == 0 {
                Instruction::tlb_flush_all();
            }
        }
    }

    pub fn get_page_table(&self) -> &PageTable {
        &self.page_table
    }

    #[inline]
    pub fn asid(&self) -> usize {
        self.asid
    }

    pub fn map_elf<T: Reader + ?Sized>(&mut self, elf: &xmas_elf::ElfFile<'_, T>, elf_file: Option<Arc<dyn File>>, offset: VirtAddr) -> 
        (MaxEndVpn, StartPoint) {
        let elf_header = elf.header;
        let ph_count = elf_header.pt2.ph_count();

        let mut max_end_vpn = offset.floor();
        let mut header_va = 0;
        let mut has_found_header_va = false;
        // map the elf data to user space
        for i in 0..ph_count {
            let ph = elf.program_header(i).unwrap();
            if ph.get_type().unwrap() == xmas_elf::program::Type::Load {
                let start_va: VirtAddr = (ph.virtual_addr() as usize + offset.0).into();
                let end_va: VirtAddr = ((ph.virtual_addr() + ph.mem_size()) as usize + offset.0).into();
                log::debug!("i: {}, start_va: {:#x}, end_va: {:#x}", i, start_va.0, end_va.0);
                if !has_found_header_va {
                    header_va = start_va.0;
                    has_found_header_va = true;
                }

                let mut map_perm = MapPerm::U;
                let ph_flags = ph.flags();
                if ph_flags.is_read() {
                    map_perm |= MapPerm::R;
                }
                if ph_flags.is_write() {
                    map_perm |= MapPerm::W;
                }
                if ph_flags.is_execute() {
                    map_perm |= MapPerm::X;
                }
               
                log::debug!("{:?}", &elf.input.read(ph.offset() as usize, 4));                
                let elf_offset_start = PhysAddr::from(ph.offset() as usize).floor().start_addr().0;
                let elf_offset_end = (ph.offset() + ph.file_size()) as usize;
                log::debug!("{:x} aligned to {:x}, now pushing ({:x}, {:x})", ph.offset() as usize, elf_offset_start, elf_offset_start, elf_offset_end);
                
                let mut map_area = UserVmArea::new(
                    start_va.floor().start_addr()..end_va.ceil().start_addr(), 
                    UserVmAreaType::Data,
                    map_perm,
                );
                map_area.file = elf_file.clone().into();
                map_area.offset = elf_offset_start;
                map_area.len = elf_offset_end - elf_offset_start;

                max_end_vpn = map_area.range_vpn().end;
                let data = if map_area.file.is_none() {
                    Some(elf.input.read(map_area.offset, map_area.len))
                } else {
                    None
                };
                log::debug!("mapelf: {:#x} {:#x} {:?}", map_area.range_va.start.0, map_area.range_va.end.0, map_area.map_perm);
                self.push_area(
                    map_area,
                    data
                );
            }
        };

        (
            max_end_vpn,
            header_va.into()
        )
    }
    
    pub fn from_elf<T: Reader + ?Sized>(elf: &xmas_elf::ElfFile<'_, T>, elf_file: Option<Arc<dyn File>>) -> 
        Result<(Self, super::StackTop, super::EntryPoint, Vec<AuxHeader>), SysError> {
        let mut ret = KVMSPACE.lock().to_user();

        let elf_header = elf.header;
        let mut entry = elf_header.pt2.entry_point() as usize;
        let ph_count = elf_header.pt2.ph_count();
        let ph_entry_size = elf.header.pt2.ph_entry_size() as usize;
        // extract the aux
        // let mut auxv = generate_early_auxv(ph_entry_size, ph_count as usize, entry);
        let mut auxv = Vec::with_capacity(64);
        auxv.push(AuxHeader::new( 
            AT_PHENT, ph_entry_size)); // ELF64 header 64bytes
        auxv.push(AuxHeader::new(AT_PHNUM, ph_count as usize));
        auxv.push(AuxHeader::new(AT_PAGESZ, Constant::PAGE_SIZE));
        auxv.push(AuxHeader::new(AT_ENTRY, entry as usize));

        if let Some((offset, interp_entry_point)) = ret.load_dl_interp_if_needed(&elf)? {
            auxv.push(AuxHeader::new(AT_BASE, offset));
            entry = interp_entry_point;
        } else {
            auxv.push(AuxHeader::new(AT_BASE, 0));
        }
        
        auxv.push(AuxHeader::new(AT_FLAGS, 0 as usize));
        auxv.push(AuxHeader::new(AT_UID, 0 as usize));
        auxv.push(AuxHeader::new(AT_EUID, 0 as usize));
        auxv.push(AuxHeader::new(AT_GID, 0 as usize));
        auxv.push(AuxHeader::new(AT_EGID, 0 as usize));
        auxv.push(AuxHeader::new(AT_PLATFORM, 0 as usize));
        auxv.push(AuxHeader::new(AT_HWCAP, 0 as usize));
        auxv.push(AuxHeader::new(AT_CLKTCK, 100 as usize));
        auxv.push(AuxHeader::new(AT_SECURE, 0 as usize));
        auxv.push(AuxHeader::new(AT_NOTELF, 0x112d as usize));

        // map the elf data to user space
        let (max_end_vpn, header_va) = ret.map_elf(&elf, elf_file, 0.into());

        let ph_head_addr = header_va.0 + elf.header.pt2.ph_offset() as usize;
        auxv.push(AuxHeader::new(AT_RANDOM, ph_head_addr));
        auxv.push(AuxHeader::new(AT_PHDR, ph_head_addr));

        ret.brk = max_end_vpn.start_addr()..max_end_vpn.start_addr();

        // map user stack with U flags
        let user_stack_bottom = Constant::USER_STACK_BOTTOM;
        let user_stack_top = Constant::USER_STACK_TOP;
        log::debug!("user_stack_bottom: {:#x}, user_stack_top: {:#x}", user_stack_bottom, user_stack_top);
        ret.push_area(
            UserVmArea::new(
                user_stack_bottom.into()..user_stack_top.into(),
                UserVmAreaType::Stack,
                MapPerm::R | MapPerm::W | MapPerm::U,
            ),
            None,
        );
        
        Ok((
            ret,
            user_stack_top,
            entry,
            auxv,
        ))
    }

    pub fn push_area(&mut self, area: UserVmArea, data: Option<&[u8]>) -> &mut UserVmArea {
        match self.areas.try_insert(area.range_vpn(), Box::new(area)) {
            Ok(area) => {
                // println!("[push_area] {:?}", area);
                if let Some(data) = data{
                    area.copy_data(&mut self.page_table, data, 0);
                }
                if !area.frames.is_empty() {
                    area.map(&mut self.page_table);
                }
                area
            },
            Err(_) => panic!("[push_area] fail")
        }
    }

    // UP only. The new tail and at most one learned interior page
    // may be installed, with existing storage, page tables and credit.
    // Capacity changes, reclaim and longer runs use the full path.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn try_grow_break(&mut self, addr: usize) -> Option<usize> {
        let delta = addr.checked_sub(self.brk.end.0)?;
        if !(PAGE_SIZE..=32 * PAGE_SIZE).contains(&delta)
            || (addr | delta) & (PAGE_SIZE - 1) != 0
            || self.brk.start >= self.brk.end || addr >= Constant::USER_ADDR_SPACE.end
            || addr >= Constant::USER_SHARE_BEG.min(Constant::USER_FILE_BEG)
        { return None; }
        let old = VirtPageNum(self.brk.end.0 >> Constant::PAGE_SIZE_BITS);
        let end = VirtPageNum(addr >> Constant::PAGE_SIZE_BITS);
        let writes = &mut self.heap_writes;
        let interior = if delta == PAGE_SIZE { None } else { writes.next_in(end.0) };
        if let Some((page, step)) = interior {
            let following = writes.next[step as usize];
            if writes.budget.left > 2 && following & HeapWrites::CONFIDENT != 0
                && page + (following & !HeapWrites::CONFIDENT) as usize + 1 < end.0
            { return None; }
        }
        // Inline both providers on this path. Otherwise an aligned
        // break extension saves the same VM state in two more frames.
        let ok = self.areas.grow_tail_with(old, end,
            |area| area.vma_type == UserVmAreaType::Heap, #[inline(always)] |heap| {
                heap.range_va.end = VirtAddr(addr);
                self.brk.end = VirtAddr(addr);
                if writes.budget.left != 0 && heap.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
                    && heap.file.is_none() && heap.map_flags.is_empty()
                {
                    writes.budget.append_cached(heap, &mut self.page_table, old, end);
                    if let Some((page, step)) = interior {
                        writes.fill_cached_hole(heap, &mut self.page_table, page, step);
                    }
                }
            });
        ok.then_some(addr)
    }

    #[inline(always)]
    fn grow_heap_vma(&mut self, old_end: VirtPageNum, new_end: VirtPageNum, new_brk: VirtAddr) -> bool {
        self.areas.grow_tail_with(old_end, new_end,
            |area| area.vma_type == UserVmAreaType::Heap, |heap| {
            heap.range_va.end = new_brk;
            self.brk.end = new_brk;
            // Tail tags and sparse interior tags draw on the same
            // bounded budget. Never touch a page beyond the new break.
            #[cfg(not(feature = "smp"))]
            if self.heap_writes.budget.left != 0 && heap.frames.len() >= 2
                && heap.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
                && heap.file.is_none() && heap.map_flags.is_empty()
            {
                if new_end.0 == old_end.0 + 1 {
                    self.heap_writes.budget.append(heap, &mut self.page_table, old_end);
                } else if new_end.0 - old_end.0 <= 32 && heap.frames.ends_at(old_end) {
                    self.heap_writes.budget.fill(heap, &mut self.page_table, VirtPageNum(new_end.0 - 1));
                }
                if self.heap_writes.stride != 0 && self.heap_writes.budget.left != 0
                    && new_end.0 - old_end.0 > 1
                {
                    self.heap_writes.predict(heap, &mut self.page_table, new_end.0);
                }
            }
        })
    }

    pub fn reset_heap_break(&mut self, new_brk: VirtAddr) -> VirtAddr {
        if new_brk.0 == 0 || new_brk == self.brk.end {
            return self.brk.end;
        }
        if new_brk < self.brk.start
            || new_brk.0 >= Constant::USER_ADDR_SPACE.end
            || new_brk.0 >= Constant::USER_SHARE_BEG.min(Constant::USER_FILE_BEG)
        {
            return self.brk.end;
        }
        let old_end = self.brk.end.ceil();
        let new_end = new_brk.ceil();
        if new_end > old_end && self.brk.start < self.brk.end {
            if self.grow_heap_vma(old_end, new_end, new_brk) { return new_brk; }
        }
        let range = match self.find_heap() {
            Some(heap) => heap.range_vpn(),
            None => {
                if new_brk > self.brk.end {
                    let new_range = self.brk.start.floor()..new_brk.ceil();
                    if self.areas.is_range_free(new_range.clone()).is_err() {
                        return self.brk.end;
                    }
                    let heap_vma = UserVmArea::new(
                        self.brk.start..new_brk,
                        UserVmAreaType::Heap,
                        MapPerm::R | MapPerm::W | MapPerm::U,
                    );
                    if self.areas.try_insert(heap_vma.range_vpn(), Box::new(heap_vma)).is_ok() {
                        self.brk.end = new_brk;
                        return new_brk;
                    } else {
                        return self.brk.end;
                    }
                } else {
                    return self.brk.end;
                }
            }
        };
        if new_brk > self.brk.end {
            let new_range = range.start..new_brk.ceil();
            if range == new_range {
                self.brk.end = new_brk;
                return new_brk;
            }
            match self.areas.extend_back(new_range) {
                Ok(heap) => {
                    heap.range_va.end = new_brk;
                    self.brk.end = new_brk;
                    return new_brk;
                }
                Err(_) => return self.brk.end,
            }
        } else if new_brk >= self.brk.start {
            self.invalidate_verified_cache();
            while let Some(range) = self.find_heap().map(|vma| vma.range_vpn()) {
                let new_range = range.start..new_brk.ceil();
                if range == new_range {
                    self.brk.end = new_brk;
                    return new_brk;
                }
                if new_range.start >= new_range.end {
                    let mut heap = self.areas.force_remove_one(range);
                    heap.unmap(&mut self.page_table, self.asid);
                    heap.frames.retire_batch();
                    // mprotect can split a heap into several VMAs. Stop at
                    // the removed segment's start so that find_heap walks
                    // its predecessor too, including private COW owners.
                    self.brk.end = heap.range_va.start;
                    if new_brk == self.brk.end { return new_brk; }
                } else {
                    match self.areas.reduce_back(new_range) {
                        Ok(_) => {
                            let heap = self.areas.get_mut(range.start).unwrap();
                            // A partial brk shrink discards the suffix permanently.
                            // Avoid building a second vector just to drop it. Keep
                            // split_off for sparse maps, SMP and unusual layouts.
                            #[cfg(not(feature = "smp"))]
                            if heap.len == 0 && heap.file.is_none() && heap.map_flags.is_empty()
                                && heap.discard_tail(&mut self.page_table, self.asid, new_end)
                            {
                                heap.range_va.end = new_brk;
                                self.brk.end = new_brk;
                                return new_brk;
                            }
                            let right = heap.split_off(new_brk.ceil());
                            right.unmap(&mut self.page_table, self.asid);
                            self.brk.end = new_brk;
                            return new_brk;
                        }
                        Err(_) => return self.brk.end,
                    }
                }
            }
            return self.brk.end;
        } else {
            return self.brk.end;
        }
    }
    
    // On a fork server, pages reached only by a child remain in the
    // executable cache, but each later child would have to clone the
    // entire frozen resident index to install even one of those pages.
    // Populate a bounded set of clean hits once in the parent. No disk
    // reads, new frames, or new leaf tables. Leave a shared index alone.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn share_cached_text(&mut self, image: &Arc<dyn File>,
        cache: &crate::fs::page::cache::PageCache)
    {
        if crate::mm::allocator::frame_counts().1 < 65536 { return; }
        for (_, area) in self.areas.iter_mut().take(16) {
            if area.range_va.start.0 % PAGE_SIZE != 0 || area.vma_type != UserVmAreaType::Data
                || !area.map_flags.is_empty()
                || area.map_perm != (MapPerm::U | MapPerm::R | MapPerm::X)
                || area.offset % PAGE_SIZE != 0
                || !matches!(&area.file, UserVmFile::File(file) if Arc::ptr_eq(file, image))
            { continue; }
            let first = area.range_va.start.floor().0;
            let count = (area.len / PAGE_SIZE).min(area.range_va.end.floor().0 - first);
            if !(8..=512).contains(&count) { continue; }
            let Some(end) = area.offset.checked_add(count * PAGE_SIZE) else { return };
            let end = end.min(cache.end() / PAGE_SIZE * PAGE_SIZE);
            if end <= area.offset { return; }
            let perm = area.map_perm;
            let Resident::Frozen(index) = &mut area.frames else { return };
            let Some(Resident::Linear { base, slots, live }) = Arc::get_mut(index) else { return };
            let mut budget = 32;
            for (&offset, page) in cache.get_pages().rlock().range(area.offset..end) {
                let vpn = VirtPageNum(first + (offset - area.offset) / PAGE_SIZE);
                let Some(slot) = slots.get_mut(vpn.0.wrapping_sub(*base)) else { continue };
                if offset % PAGE_SIZE != 0 || slot.is_some() || page.is_dirty()
                    || !self.page_table.small_entries_from(vpn)
                    .is_some_and(|entries| entries[0].bits == 0)
                { continue; }
                // The VM lock protects the existing leaf. Publish its
                // backing owner first, exactly as for ELF fault-around.
                self.page_table.map_vacant_run(vpn, 1, perm, false, |_| {
                    let frame = page.frame();
                    let ppn = frame.range_ppn.start;
                    *slot = Some(frame);
                    *live += 1;
                    Some(ppn)
                });
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                budget -= 1;
                if budget == 0 { break; }
            }
            return;
        }
    }

    pub fn from_existed(uvm_space: &mut Self) -> Self {
        let mut ret = KVMSPACE.lock().to_user();
        ret.brk = uvm_space.brk.clone();
        #[cfg(not(feature = "smp"))]
        let mut write_protected = false;
        uvm_space.invalidate_verified_cache();
        // The parent yields non-overlapping VMAs in address order.
        // Build the empty child index in the same pass as its PTEs.
        let parent_table = &mut uvm_space.page_table;
        let child_table = &mut ret.page_table;
        let regions = uvm_space.areas.iter_mut().map(|(_, area)| {
            let (new_area, changed) = area.clone_cow(parent_table);
            #[cfg(not(feature = "smp"))]
            {
                write_protected |= changed;
            }
            #[cfg(feature = "smp")]
            let _ = changed;
            // A freshly cloned resident frame is already shared with
            // the parent. Build the child's PTEs without loading its Arc
            // count for every page. MAP_SHARED keeps its original access.
            let private = !new_area.map_flags.contains(MapFlags::SHARED);
            match new_area.frames.view() {
                Resident::Linear { base, slots, live } => {
                    // A clone can have holes, including wholly empty leaf
                    // ranges. Never allocate child page tables for holes.
                    if *live != 0 {
                        child_table.map_fork_slots(
                            VirtPageNum(*base), slots, new_area.map_perm, private,
                            |frame| frame.range_ppn.start,
                        );
                    }
                }
                Resident::Tree(tree) => {
                    // Sparse areas already have ordered live entries. Avoid
                    // rebuilding a generic full VPN range for every fork.
                    child_table.map_small_pages(
                        tree.iter().map(|(&vpn, frame)| (vpn, frame.range_ppn.start, private)),
                        new_area.map_perm,
                    );
                }
                Resident::Frozen(_) => unreachable!(),
            }
            (new_area.range_vpn(), Box::new(new_area))
        });
        if ret.areas.append_sorted(regions).is_err() {
            panic!("overlapping VMA during fork");
        }
        // With one CPU, the parent cannot resume and the child cannot start
        // until the syscall returns. Flush once after the PTE changes.
        #[cfg(not(feature = "smp"))]
        if write_protected {
            unsafe {
                if uvm_space.asid != 0 {
                    Instruction::tlb_flush_asid(uvm_space.asid);
                } else {
                    Instruction::tlb_flush_all();
                }
            }
        }
        ret
    }
    
    // Search near the last allocation first. Always check the range map,
    // including after MAP_FIXED. Retry from the beginning on fragmentation.
    fn mmap_gap(&mut self, file: bool, pages: usize) -> Result<Range<VirtPageNum>, SysError> {
        let (hint, low, high) = if file {
            (&mut self.file_hint, Constant::USER_FILE_BEG, Constant::USER_FILE_END)
        } else {
            (&mut self.anon_hint, Constant::USER_SHARE_BEG, Constant::USER_SHARE_END)
        };
        let low = VirtAddr(low).floor();
        let high = VirtAddr(high).floor();
        if *hint >= high {
            *hint = low;
        }
        let gap = self.areas.find_free_range(*hint..high, pages)
            .or_else(|| if *hint == low { None } else { self.areas.find_free_range(low..high, pages) })
            .ok_or(SysError::ENOMEM)?;
        *hint = gap.end;
        Ok(gap)
    }

    pub fn alloc_mmap_area(&mut self, va: VirtAddr, len: usize, perm: MapPerm, flags: MmapFlags, file: Arc<dyn File>, offset: usize) -> Result<VirtAddr, SysError> {
        if len == 0 {
            return Err(SysError::EINVAL);
        }
        let len = (va.page_offset() + len - 1 + Constant::PAGE_SIZE) & !(Constant::PAGE_SIZE - 1);
        let range = if flags.contains(MmapFlags::MAP_FIXED) {
            let range = va.floor()..(va+len).ceil();
            self.areas.is_range_free(range.clone()).map_err(|_| SysError::ENOMEM)?;
            range
        } else {
            self.mmap_gap(true, len / Constant::PAGE_SIZE)?
        };
        let range_va = range.start.start_addr()..range.end.start_addr();
        let start = range_va.start;
        let mut vma = UserVmArea::new_mmap(range_va, perm, flags, UserVmFile::File(file.clone()), offset, len);
        if vma.map_flags.contains(MapFlags::SHARED) && file.writable() {
            if let Ok(inode) = file.inode() {
                if let Ok(tmp) = inode.downcast_arc::<crate::fs::tmpfs::inode::TmpInode>() {
                    vma.memfd_mapping = tmp.begin_shared_mapping(perm.contains(MapPerm::W))?;
                }
            }
        }
        self.push_area(vma, None);
        Ok(start)
    }

    pub(crate) fn mmap_private_anon(&mut self, va: VirtAddr, len: usize, perm: MapPerm, flags: MmapFlags) -> Result<VirtAddr, SysError> {
        self.insert_anon_area(va, len, perm, flags, None, true)
    }

    pub fn alloc_anon_area(&mut self, va: VirtAddr, len: usize, perm: MapPerm, flags: MmapFlags, shm: Option<Arc<ShmObj>>) -> Result<VirtAddr, SysError> {
        self.insert_anon_area(va, len, perm, flags, shm, false)
    }

    fn insert_anon_area(&mut self, va: VirtAddr, len: usize, perm: MapPerm, flags: MmapFlags, shm: Option<Arc<ShmObj>>, prefill: bool) -> Result<VirtAddr, SysError> {
        if len == 0 {
            return Err(SysError::EINVAL);
        }
        if flags.contains(MmapFlags::MAP_SHARED) && shm.is_none() {
            return Err(SysError::EINVAL);
        }
        let len = (va.page_offset() + len - 1 + Constant::PAGE_SIZE) & !(Constant::PAGE_SIZE - 1);
        let va= va.floor().start_addr();
        let range = if flags.contains(MmapFlags::MAP_FIXED) {
            let range = va.floor()..(va+len).ceil();
            self.areas.is_range_free(range.clone()).map_err(|_| SysError::ENOMEM)?;
            range
        } else {
            // Most anonymous allocations append at the hint. Let try_insert
            // validate that interval once instead of walking the tree three
            // times. A collision must still use the normal gap search.
            if shm.is_none() && self.anon_hint >= VirtAddr(Constant::USER_SHARE_BEG).floor() {
                let start = self.anon_hint;
                let end = start + len / Constant::PAGE_SIZE;
                if end <= VirtAddr(Constant::USER_SHARE_END).floor() {
                    let va = start.start_addr();
                    let fresh = || Box::try_new(UserVmArea::new_mmap(va..end.start_addr(),
                        perm, flags, UserVmFile::None, va.0, len)).map_err(|_| SysError::ENOMEM);
                    #[cfg(feature = "smp")]
                    let vma = fresh()?;
                    #[cfg(not(feature = "smp"))]
                    let vma = if flags == (MmapFlags::MAP_PRIVATE | MmapFlags::MAP_ANONYMOUS) {
                        if let Some(mut area) = self.spare_anon.take(perm) {
                            // Resident::prepare re-bases the empty slot
                            // array on the first fault of the new mapping.
                            area.range_va = va..end.start_addr();
                            area.offset = va.0;
                            area.len = len;
                            area.map_perm = perm;
                            area
                        } else { fresh()? }
                    } else { fresh()? };
                    #[cfg(not(feature = "smp"))]
                    let credit = if len <= 32 * PAGE_SIZE {
                        &mut self.anon_first_writes
                    } else {
                        &mut self.arena_first_writes
                    };
                    #[cfg(not(feature = "smp"))]
                    if prefill && credit.left != 0 && len <= 256 * PAGE_SIZE
                        && perm == (MapPerm::R | MapPerm::W | MapPerm::U)
                        && flags == (MmapFlags::MAP_PRIVATE | MmapFlags::MAP_ANONYMOUS)
                    {
                        // Obtain a mutable area only *after* checking disjointness.
                        // Keep mremap, MAP_FIXED, guards and shared VMAs lazy.
                        let table = &mut self.page_table;
                        if self.areas.insert_disjoint_with(start..end, vma, |area| {
                            credit.fill(area, table, start);
                        }).is_ok() {
                            self.anon_hint = end;
                            return Ok(va);
                        }
                    } else if self.areas.insert_disjoint(start..end, vma).is_ok() {
                        self.anon_hint = end;
                        return Ok(va);
                    }
                    #[cfg(feature = "smp")]
                    if self.areas.insert_disjoint(start..end, vma).is_ok() {
                        self.anon_hint = end;
                        return Ok(va);
                    }
                }
            }
            self.mmap_gap(false, len / Constant::PAGE_SIZE)?
        };
        let range_va = range.start.start_addr()..range.end.start_addr();
        let start = range_va.start;
        if let Some(shm) = shm {
            let vma = UserVmArea::new_mmap(range_va.clone(), perm, flags, UserVmFile::Shm(shm), 0, len);
            self.push_area(vma, None);
        } else {
            let vma = UserVmArea::new_mmap(range_va.clone(), perm, flags, UserVmFile::None, range_va.start.0, len);
            self.push_area(vma, None);
        }
        Ok(start)
    }

    /// try union the VMAs in a given vpn range, if all sucess, return Ok 
    fn try_union(&mut self, vpn: VirtPageNum, pg_len: usize) -> Result<(), ()> {
        let mut start = vpn;
        let end = vpn + pg_len;
        while start < end {
            let vma1 = self.areas.get(start).ok_or(())?;
            let new_start = vma1.range_vpn().end;
            if new_start >= end {
                return Ok(());
            }
            let vma2: &UserVmArea = self.areas.get(new_start).ok_or(())?;
            if vma1.check_back_contiguous(vma2) {
                let vma2 = self.areas.force_remove_one(vma2.range_vpn());
                let vma1 = self.areas.get_mut(start).unwrap();
                vma1.push_back_unchecked(*vma2);
                let new_range = vma1.range_vpn().clone();
                let _ = self.areas.extend_back(new_range);
                start = new_start;
            } else {
                return Err(());
            }
        }
        Ok(())
    }
    
    /// Shared mappings and read/write use the same cache pages. Collect
    /// writeback targets while the VM is stable, then perform I/O unlocked.
    pub fn sync_targets(&self, range: Range<VirtPageNum>, sync: bool)
        -> Result<Vec<Arc<dyn crate::fs::vfs::Inode>>, SysError>
    {
        let mut targets = Vec::new();
        let mut start = range.start;
        while start < range.end {
            let area = self.areas.get(start).ok_or(SysError::ENOMEM)?;
            let end = range.end.min(area.range_vpn().end);
            if sync && area.map_flags.contains(MapFlags::SHARED) {
                if let UserVmFile::File(file) = &area.file {
                    let inode = file.inode()?;
                    if let Some(cache) = inode.cache().filter(|_| file.writable()) {
                        let pages = cache.get_pages().rlock();
                        // A store through an already writable PTE can bypass
                        // the file write path. Include every resident alias,
                        // even when mprotect has since removed write access.
                        let base = area.range_vpn().start;
                        for (vpn, frame) in area.frames.range(start..end) {
                            let offset = area.offset.checked_add((vpn.0 - base.0) * PAGE_SIZE)
                                .ok_or(SysError::EOVERFLOW)?;
                            if let Some(page) = pages.get(&offset) {
                                if page.ppn() == frame.range_ppn.start {
                                    page.set_dirty();
                                }
                            }
                        }
                    }
                    if !targets.iter().any(|other| Arc::ptr_eq(other, &inode)) {
                        targets.push(inode);
                    }
                }
            }
            start = end;
        }
        Ok(targets)
    }

    /// Drop only resident private pages. Keep the VMA and shared backing
    /// intact so the ordinary fault path can restore the mapping later.
    pub fn advise_range(&mut self, range: Range<VirtPageNum>, discard: bool) -> Result<(), SysError> {
        if discard {
            self.invalidate_verified_range(range.start, range.end);
        }
        let mut start = range.start;
        while start < range.end {
            start = self.areas.with_containing_mut(start, |area| {
                let end = area.range_vpn().end.min(range.end);
                if discard && !area.map_flags.contains(MapFlags::SHARED) {
                    // Eager ELF segments without a backing file cannot be refaulted.
                    if area.vma_type == UserVmAreaType::Data {
                        return Err(SysError::EINVAL);
                    }
                    if (start..end) == area.range_vpn() {
                        area.unmap(&mut self.page_table, self.asid);
                        area.frames.retire_batch();
                        area.frames.clear();
                        return Ok(end);
                    }
                    // Unused prefixes below a stack's first touched page
                    // need no detachment, page-table walk or TLB invalidation.
                    // A frozen map can stay shared with the parent on a miss.
                    let empty = match area.frames.view() {
                        Resident::Linear { base, slots, live } =>
                            *live == 0 || end.0 <= *base || start.0 >= *base + slots.len(),
                        // A large downward-growing stack may have just
                        // a few frames at the very top of a sparse map.
                        Resident::Tree(tree) => tree.first_key_value()
                            .is_none_or(|(&first, _)| first >= end),
                        Resident::Frozen(_) => unreachable!(),
                    };
                    if empty { return Ok(end); }
                    // A partial discard mutates the slot array. Restore it
                    // here so a dense snapshot need not promote to a tree.
                    area.frames.detach();
                    // One search even for a sparse range. A discarded frame
                    // stays pinned until its stale translation is invalidated.
                    // In particular, a failed unmap leaves that frame in the map.
                    if let Resident::Linear { base, slots, live } = &mut area.frames {
                        let lo = start.0.saturating_sub(*base).min(slots.len());
                        let hi = end.0.saturating_sub(*base).min(slots.len());
                        // Same invariant as whole-area unmap: only resident
                        // slots have a PTE. Reuse the upper-level walk and
                        // keep every frame pinned until the ASID flush.
                        #[cfg(not(feature = "smp"))]
                        if hi - lo >= 8 && *live >= 8 {
                            // MADV_DONTNEED over sparse allocations often spans
                            // only untouched pages. Skip upper-level walks and
                            // TLB work when the whole interval is already empty.
                            if slots[lo..hi].iter().all(Option::is_none) {
                                if hi == slots.len() {
                                    Resident::trim_vacant(slots, lo);
                                }
                                return Ok(end);
                            }
                            let retired = UserVmArea::detach_linear(
                                &mut self.page_table, self.asid, VirtPageNum(*base + lo), &mut slots[lo..hi],
                            );
                            // A prefix or middle hole preserves the offsets of
                            // all surviving pages. A suffix can be truncated,
                            // reducing work on a subsequent fork or discard.
                            if hi == slots.len() {
                                Resident::trim_vacant(slots, lo);
                            }
                            *live -= retired;
                            return Ok(end);
                        }
                        for (i, slot) in slots[lo..hi].iter_mut().enumerate() {
                            if slot.is_none() { continue; }
                            let vpn = VirtPageNum(*base + lo + i);
                            self.page_table.unmap(vpn).map_err(|_| SysError::EFAULT)?;
                            unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                            slot.take();
                            *live -= 1;
                        }
                    } else if end == start + 1 {
                        // Most small heap discards cover one page. Look it
                        // up once, including the already-discarded case.
                        if let alloc::collections::btree_map::Entry::Occupied(entry) = area.frames.tree().entry(start) {
                            self.page_table.unmap(start).map_err(|_| SysError::EFAULT)?;
                            unsafe { Instruction::tlb_flush_addr(start.start_addr().0); }
                            entry.remove();
                        }
                    } else {
                        Self::discard_resident(&mut self.page_table, self.asid, area, start..end)?;
                    }
                }
                Ok(end)
            }).ok_or(SysError::ENOMEM)??;
        }
        Ok(())
    }

    #[inline(never)]
    fn discard_resident(
        table: &mut PageTable, asid: usize, area: &mut UserVmArea, range: Range<VirtPageNum>,
    ) -> Result<(), SysError> {
        // Hold removed frames until the matching TLB flush. Traversal
        // continues at the successor, including across B-tree node merges.
        let mut cursor = area.frames.tree().lower_bound_mut(core::ops::Bound::Included(&range.start));
        loop {
            // Avoid constructing and dropping a retirement batch for
            // a hole or the empty suffix following exactly 32 removals.
            if cursor.peek_next().is_none_or(|(&vpn, _)| vpn >= range.end) {
                return Ok(());
            }
            let mut retired = [const { None }; 32];
            let mut count = 0;
            let mut failed = false;
            for slot in &mut retired {
                let Some((&vpn, _)) = cursor.peek_next() else { break };
                if vpn >= range.end { break; }
                if table.unmap(vpn).is_err() {
                    failed = true;
                    break;
                }
                *slot = cursor.remove_next();
                count += 1;
            }
            unsafe {
                if count < 8 {
                    for (vpn, _) in retired[..count].iter().flatten() {
                        Instruction::tlb_flush_addr(vpn.start_addr().0);
                    }
                } else if asid != 0 {
                    Instruction::tlb_flush_asid(asid);
                } else {
                    Instruction::tlb_flush_all();
                }
            }
            if failed { return Err(SysError::EFAULT); }
            if count < retired.len() { return Ok(()); }
        }
    }

    fn note_unmap(&mut self, vpn: VirtPageNum, end: VirtPageNum) {
        self.invalidate_verified_range(vpn, end);
        let addr = vpn.start_addr().0;
        if (Constant::USER_SHARE_BEG..Constant::USER_SHARE_END).contains(&addr) {
            self.anon_hint = self.anon_hint.min(vpn);
        } else if (Constant::USER_FILE_BEG..Constant::USER_FILE_END).contains(&addr) {
            self.file_hint = self.file_hint.min(vpn);
        }
    }

    /// munmap already walks VMAs. Avoid merging trees only to drop them.
    pub fn unmap_next(&mut self, vpn: VirtPageNum, end: VirtPageNum) -> Result<VirtPageNum, SysError> {
        if let Some((next, mut area)) = self.areas.remove_whole(vpn, end) {
            self.note_unmap(vpn, next);
            area.unmap(&mut self.page_table, self.asid);
            area.frames.retire_batch();
            #[cfg(not(feature = "smp"))]
            self.spare_anon.recycle(area);
            return Ok(next);
        }
        let limit = self.areas.get(vpn).map_or(end, |v| v.range_vpn().end.min(end));
        let area = self.unmap(vpn.start_addr(), (limit.0 - vpn.0) * PAGE_SIZE)?;
        Ok(area.range_vpn().end)
    }

    /// unmap one vma in the vpn range `va.floor()..(va+len).ceil()`
    /// return Err when no matched vma
    pub fn unmap(&mut self, va: VirtAddr, len: usize) -> Result<UserVmArea, SysError> {
        let vpn = va.floor();
        let pg_len = (va + len).ceil().0 - vpn.0;
        self.note_unmap(vpn, vpn + pg_len);
        // Whole mappings need neither VMA splitting nor frame-tree migration.
        let range = vpn..vpn + pg_len;
        if self.areas.get(vpn).is_some_and(|area| area.range_vpn() == range) {
            let area = *self.areas.force_remove_one(range);
            area.unmap(&mut self.page_table, self.asid);
            return Ok(area);
        }
        let _ = self.try_union(vpn, pg_len);
        
        let mut mid: UserVmArea;
        let old_range;
        let new_range;
        let matched_range = self.areas.range(vpn..vpn+pg_len).next().map(|(r, _)| r);
        if let Some((range_vpn, front)) = self.areas.get_key_value_mut(vpn) {
            mid = front.split_off(va.floor());
            new_range = front.range_vpn();
            old_range = range_vpn;
        } else if let Some(vma_range) = matched_range {
            mid = *self.areas.force_remove_one(vma_range);
            if vpn + pg_len < mid.range_vpn().end {
                let back = mid.split_off(vpn + pg_len);
                if !back.range_va.is_empty() {
                    self.areas.try_insert(back.range_vpn(), Box::new(back)).map_err(|_| {
                        log::warn!("[unmap] try insert error");
                        SysError::EFAULT
                    })?;
                }
            }
            mid.unmap(&mut self.page_table, self.asid);
            return Ok(mid);
        } else {
            log::warn!("[unmap] no matched area");
            return Err(SysError::EINVAL);
        }

        if new_range.is_empty() {
            // front area is empty, remove it
            self.areas.force_remove_one(old_range);
        } else {
            // front area is not empty, update rangemap
            let _ = self.areas.reduce_back(new_range);
        }

        if vpn + pg_len < mid.range_vpn().end {
            let back = mid.split_off(vpn + pg_len);
            if !back.range_va.is_empty() {
                self.areas.try_insert(back.range_vpn(), Box::new(back)).map_err(|_| {
                        log::warn!("[unmap] try insert error");
                        SysError::EFAULT 
                    }
                )?;
            }
        }
        
        mid.unmap(&mut self.page_table, self.asid);

        Ok(mid)
    }

    // A restored guard can meet its old mapping on either side. Check
    // each boundary independently: one mismatch must not mask the other.
    // try_union requires matching permissions, flags, backing and offset.
    fn rejoin_private_edge(&mut self, edge: VirtPageNum) {
        if edge.0 != 0 {
            let _ = self.try_union(edge - 1, 2);
        }
    }

    /// Dynamically change protection flags of the memory range [va, va + len)
    pub fn protect(&mut self, va: VirtAddr, len: usize, perm: MapPerm) -> Result<(), SysError> {
        if va.page_offset() != 0 {
            return Err(SysError::EINVAL);
        }
        if len == 0 {
            return Ok(());
        }
        let end_va = va.0.checked_add(len).ok_or(SysError::ENOMEM)?;
        if end_va > Constant::USER_ADDR_SPACE.end {
            return Err(SysError::ENOMEM);
        }

        let start_vpn = va.floor();
        let end_vpn = VirtAddr::from(end_va).ceil();

        self.invalidate_verified_range(start_vpn, end_vpn);
        // Anonymous stack setup commonly enables a suffix, leaving a
        // guard below it. A cursor can validate, resize and insert the
        // suffix in one descent. Live mappings take the full PTE path.
        #[cfg(not(feature = "smp"))]
        if end_vpn == self.anon_hint && start_vpn < end_vpn
            && perm == (MapPerm::R | MapPerm::W | MapPerm::U)
        {
            let table = &mut self.page_table;
            let credits = &mut self.anon_last_writes;
            let spares = &mut self.spare_anon;
            let adjacent = self.areas.split_suffix_if(start_vpn..end_vpn,
                |area| area.vma_type == UserVmAreaType::Mmap && area.file.is_none()
                    && area.map_flags.is_empty() && area.map_perm == MapPerm::U
                    && area.memfd_mapping.is_none() && area.frames.is_empty(),
                |area| {
                    if let Some(mut back) = spares.take(perm) {
                        // The covering interval is private anonymous
                        // PROT_NONE with no resident pages. Reproduce
                        // split_off's byte offsets without replacing
                        // the recycled empty slot array.
                        let split = start_vpn.start_addr();
                        let prefix = (start_vpn.0 - area.range_va.start.floor().0) * PAGE_SIZE;
                        back.range_va = split..area.range_va.end;
                        back.offset = area.offset + prefix;
                        back.len = area.len.saturating_sub(prefix);
                        back.map_perm = perm;
                        area.len -= back.len;
                        area.range_va.end = split;
                        back
                    } else {
                        let mut back = Box::new(area.split_off(start_vpn));
                        back.map_perm = perm;
                        back
                    }
                }, |back| {
                    if credits.left != 0 {
                        credits.fill(back, table, end_vpn - 1);
                    }
                });
            if let Some(adjacent) = adjacent {
                if adjacent { self.rejoin_private_edge(end_vpn); }
                return Ok(());
            }
        }
        // A newly reserved private stack often has a guard at one
        // edge. No physical page, PTE, file mapping or permission check
        // on a shared object can be skipped for an existing mapping.
        // Keep the prefix in the tree, split at most once, and leave
        // the ordinary multi-area update untouched on any mismatch.
        if let Some((range, area)) = self.areas.range_contain_key_value_mut(start_vpn..end_vpn) {
            if area.vma_type == UserVmAreaType::Mmap && area.file.is_none()
                && area.map_flags.is_empty() && area.frames.is_empty()
            {
                if area.map_perm == perm { return Ok(()); }
                if range.start == start_vpn && range.end == end_vpn {
                    area.map_perm = perm;
                    self.rejoin_private_edge(start_vpn);
                    self.rejoin_private_edge(end_vpn);
                    return Ok(());
                }
                if range.start == start_vpn || range.end == end_vpn {
                    let split = if range.start == start_vpn { end_vpn } else { start_vpn };
                    let mut back = area.split_off(split);
                    if range.start == start_vpn {
                        area.map_perm = perm;
                    } else {
                        back.map_perm = perm;
                    }
                    self.areas.reduce_back(range.start..split).expect("interior VMA split");
                    // Both parts are nonempty and contained in the old
                    // interval. The existing exclusive VM lock covers both.
                    self.areas.insert_disjoint(split..range.end, Box::new(back))
                        .unwrap_or_else(|_| unreachable!("disjoint guard range"));
                    // The new interior edge has different permissions.
                    let outside = if range.start == start_vpn { start_vpn } else { end_vpn };
                    self.rejoin_private_edge(outside);
                    return Ok(());
                }
            }
        }

        // 1. Validate complete coverage and permission constraints across [start_vpn, end_vpn)
        let mut check_vpn = start_vpn;
        while check_vpn < end_vpn {
            if let Some(vma) = self.areas.get(check_vpn) {
                if perm.contains(MapPerm::W) && vma.map_flags.contains(MapFlags::SHARED) {
                    if let UserVmFile::File(ref file) = vma.file {
                        if !file.writable() {
                            return Err(SysError::EACCES);
                        }
                        let inode = file.inode()?;
                        inode.check_write_mount()?;
                        if let Some(tmp) = inode.downcast_ref::<crate::fs::tmpfs::inode::TmpInode>() {
                            tmp.check_shared_write(vma.memfd_mapping.as_ref())?;
                        }
                    }
                }
                check_vpn = vma.range_vpn().end;
            } else {
                return Err(SysError::ENOMEM);
            }
        }

        // 2. Modify permissions of each overlapping VMA in [start_vpn, end_vpn)
        let mut curr_vpn = start_vpn;
        while curr_vpn < end_vpn {
            let vma_range = self.areas.get(curr_vpn).unwrap().range_vpn();
            let mut vma = self.areas.force_remove_one(vma_range);

            // If VMA starts before start_vpn, preserve prefix with original permissions
            if vma.range_vpn().start < start_vpn {
                let mid_and_back = vma.split_off(start_vpn);
                self.areas.insert_disjoint(vma.range_vpn(), vma).map_err(|_| SysError::EFAULT)?;
                vma = Box::new(mid_and_back);
            }

            // If VMA extends past end_vpn, preserve suffix with original permissions
            if vma.range_vpn().end > end_vpn {
                let back = vma.split_off(end_vpn);
                self.areas.insert_disjoint(back.range_vpn(), Box::new(back)).map_err(|_| SysError::EFAULT)?;
            }

            // Before any writable PTE can appear, restore per-VMA
            // references so private pages still pass through normal COW.
            if perm.contains(MapPerm::W) { vma.frames.detach(); }
            vma.map_perm = perm;

            // Synchronize page table entries and flush TLB for all present physical frames
            for (vpn, frame) in vma.frames.iter() {
                if let Some((pte, _)) = self.page_table.find_pte(vpn) {
                    if pte.is_valid() {
                        let mut effective = perm;
                        if perm.contains(MapPerm::W) && !vma.map_flags.contains(MapFlags::SHARED)
                            && frame.get_owners() > 1
                        {
                            effective.remove(MapPerm::W);
                        }
                        // Update R/W/X together, preserving the page's privilege.
                        effective.set(MapPerm::U, pte.is_user());
                        pte.set_flags(effective);
                        unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                    }
                }
            }

            let next_vpn = vma.range_vpn().end;
            self.areas.insert_disjoint(vma.range_vpn(), vma).map_err(|_| SysError::EFAULT)?;
            curr_vpn = next_vpn;
        }

        // 3. Try to merge contiguous adjacent VMAs that now share identical flags and permissions
        if start_vpn.0 > 0 {
            if let Some(prev) = self.areas.get(start_vpn - 1) {
                let prev_start = prev.range_vpn().start;
                let _ = self.try_union(prev_start, end_vpn.0 - prev_start.0);
            } else {
                let _ = self.try_union(start_vpn, end_vpn.0 - start_vpn.0);
            }
        } else {
            let _ = self.try_union(start_vpn, end_vpn.0 - start_vpn.0);
        }

        // A resident guard took the page-table path. Restoring the
        // first/middle page must also reconnect the untouched suffix.
        if self.areas.get(end_vpn - 1).is_some_and(|vma| {
            vma.vma_type == UserVmAreaType::Mmap && vma.file.is_none()
                && vma.map_flags.is_empty()
        }) {
            self.rejoin_private_edge(end_vpn);
        }

        Ok(())
    }
    
    /// The caller has validated the source VMA and the userspace limit.
    pub fn grow_mapping(&mut self, start: VirtAddr, end: VirtAddr) -> bool {
        let Ok(area) = self.areas.extend_back(start.floor()..end.ceil()) else {
            return false;
        };
        let previous_end = area.range_va.end;
        area.len += end.0 - previous_end.0;
        area.range_va.end = end;
        if self.anon_hint == previous_end.ceil() {
            self.anon_hint = end.ceil();
        }
        true
    }

    pub fn check_free(&self, va: VirtAddr, len: usize) -> Result<(), ()> {
        let range = va.floor()..(va+len).ceil();
        self.areas.is_range_free(range)
    }
    
    pub fn get_area_view(&self, va: VirtAddr) -> Option<UserVmAreaView> {
        let area = self.areas.get(va.floor())?;
        Some(area.as_ref().into())
    }

    pub fn get_area_mut(&mut self, va: VirtAddr) -> Option<&mut UserVmArea> {
        self.areas.get_mut(va.floor()).map(Box::as_mut)
    }

    pub fn get_area_ref(&self, va: VirtAddr) -> Option<&UserVmArea> {
        self.areas.get(va.floor()).map(Box::as_ref)
    }

    pub fn handle_page_fault(&mut self, va: VirtAddr, access_type: super::PageFaultAccessType) -> Result<(), ()> {
        let vpn = va.floor();
        self.areas.with_containing_mut(vpn, |area| {
            #[cfg(not(feature = "smp"))]
            if va.0 >= Constant::USER_SHARE_BEG && access_type == PageFaultAccessType::WRITE
                && area.range_va.start == vpn.start_addr() && area.range_va.end.ceil() == self.anon_hint
                && area.frames.is_empty() && area.file.is_none() && area.map_flags.is_empty()
                && area.vma_type == UserVmAreaType::Mmap && area.len <= PAGE_SIZE * 256
                && area.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
            {
                area.handle_page_fault(&mut self.page_table, vpn, access_type)?;
                if area.len <= 32 * PAGE_SIZE {
                    self.anon_first_writes.observe();
                } else {
                    self.arena_first_writes.observe();
                }
                return Ok(());
            }
            #[cfg(not(feature = "smp"))]
            if access_type == PageFaultAccessType::WRITE && vpn + 1 == self.anon_hint
                && area.vma_type == UserVmAreaType::Mmap && area.file.is_none()
                && area.map_flags.is_empty() && area.frames.is_empty()
                && area.range_va.end.ceil() == self.anon_hint && area.len > PAGE_SIZE
                && area.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
            {
                area.handle_page_fault(&mut self.page_table, vpn, access_type)?;
                self.anon_last_writes.observe();
                return Ok(());
            }
            #[cfg(not(feature = "smp"))]
            if area.vma_type == UserVmAreaType::Heap && access_type == PageFaultAccessType::WRITE
                && area.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
                && area.file.is_none() && area.map_flags.is_empty()
                && matches!(&area.frames, Resident::Linear { .. }) && area.frames.get(&vpn).is_none()
            {
                // Only a successful first write earns more prefill. Never
                // train on a COW, an access violation or an existing owner.
                // Area, permissions and vacancy have already been checked.
                // Isolated headers can go straight to the existing leaf.
                // Preserve fault-around for sequential interior pages.
                if !((vpn + 1 == area.range_va.end.ceil() || isolated_touch(&area.frames, vpn))
                    && try_private_write(area, &mut self.page_table, vpn))
                {
                    area.handle_page_fault(&mut self.page_table, vpn, access_type)?;
                }
                let limit = area.range_va.end.ceil().0.min(self.brk.end.ceil().0);
                if vpn.0 + 1 < limit {
                    self.heap_writes.observe(vpn.0);
                    // Refill a larger window only for a learned stride
                    // after exhausting the previous allowance.
                    let h = &mut self.heap_writes;
                    h.budget = if h.budget.left == 0 && h.stride != 0
                        && h.next[h.stride as usize] & HeapWrites::CONFIDENT != 0
                    {
                        WriteBudget { left: 15, window: 7 }
                    } else { WriteBudget::initial() };
                    self.heap_writes.predict(area, &mut self.page_table, limit);
                } else {
                    self.heap_writes.budget.observe();
                    if area.frames.len() >= 2 {
                        crate::mm::allocator::replenish_heap_owners();
                    }
                }
                return Ok(());
            }
            // Sparse allocator arenas may interleave multiple independent
            // streams. Learn only successful new writes, never existing
            // mappings, COW faults, stack growth or protection faults.
            #[cfg(not(feature = "smp"))]
            if access_type == PageFaultAccessType::WRITE
                && area.vma_type == UserVmAreaType::Mmap
                && area.file.is_none() && area.map_flags.is_empty()
                && area.map_perm == (MapPerm::R | MapPerm::W | MapPerm::U)
                && (32..=256).contains(&(area.range_va.end.ceil().0 - area.range_va.start.floor().0))
                && isolated_touch(&area.frames, vpn)
                && try_private_write(area, &mut self.page_table, vpn)
            {
                SparseWrites::observe(&mut self.anon_patterns, area, &mut self.page_table, vpn);
                return Ok(());
            }
            area.handle_page_fault(&mut self.page_table, vpn, access_type)
        }).unwrap_or(Err(()))
    }
    
    pub fn access_no_fault(&mut self, va: VirtAddr, len: usize, access_type: super::PageFaultAccessType) -> bool {
        let mut vpn = va.floor();
        let end = (va+len).floor();
        while vpn < end {
            if let Some(area) = self.areas.get_mut(vpn) {
                for vpn in vpn..end.min(area.range_vpn().end) {
                    if !area.access_no_fault(vpn, access_type) {
                        return false;
                    }
                }
                vpn = area.range_vpn().end;
            } else {
                return false;
            }
        }
        return true;
    }
    
    /// A masked synchronous trap can only use an already verified read
    /// range. Nothing in this path can change mappings or take a fault.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn resident_input(&self, addr: usize, len: usize) -> bool {
        let limit = Constant::USER_ADDR_SPACE.end;
        if addr == 0 || addr >= limit || len == 0 || len > limit - addr { return false; }
        let first = addr >> Constant::PAGE_SIZE_BITS;
        let last = (addr + len - 1) >> Constant::PAGE_SIZE_BITS;
        self.verified_read.iter().any(|r| r.start <= first && last < r.end)
    }

    // Small socket I/O may straddle two noncontiguous frames. Validate
    // the whole VA interval before consuming data. A full syscall owns
    // all lazy-page, dirty-bit and COW faults. No PTE is updated here.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn resident_socket_span(&mut self, addr: usize, len: usize, write: bool) -> bool {
        let limit = Constant::USER_ADDR_SPACE.end;
        if addr == 0 || addr >= limit || len == 0 || len > limit - addr { return false; }
        let first = addr >> Constant::PAGE_SIZE_BITS;
        let last = (addr + len - 1) >> Constant::PAGE_SIZE_BITS;
        // Same ranges as ensure_access, invalidated on fork, COW
        // capture, mprotect and unmap. A read never grants a write.
        let ranges = if write { &self.verified_write } else { &self.verified_read };
        if ranges.iter().any(|r| r.start <= first && last < r.end) { return true; }
        if !self.resident_socket_ptes(first, last, write) { return false; }
        // The complete span passed the same leaf checks as verify_pages.
        // Share its permission-specific cache and invalidation lifetime.
        self.remember_verified(first, last + 1, write);
        true
    }

    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    fn resident_socket_ptes(&self, first: usize, last: usize, write: bool) -> bool {
        let Some(entries) = self.page_table.small_entries_from(VirtPageNum(first))
            else { return false; };
        let valid = |pte: &PageTableEntry| pte.is_valid() && pte.is_user() && pte.is_access()
            && if write { pte.is_writable() && pte.is_dirty() } else { pte.is_readable() };
        if !valid(&entries[0]) { return false; }
        if last == first { return true; }
        if last != first + 1 { return false; }
        if let Some(second) = entries.get(1) { return valid(second); }
        self.page_table.small_entries_from(VirtPageNum(last)).is_some_and(|e| valid(&e[0]))
    }

    // socklen_t is both an input and an output. One walk must check
    // both permissions, including LoongArch's separate no-read bit.
    #[cfg(not(feature = "smp"))]
    #[inline]
    pub(crate) fn resident_length(&self, addr: usize) -> Option<usize> {
        if addr == 0 || addr >= Constant::USER_ADDR_SPACE.end || addr % 4 != 0 { return None; }
        let va = VirtAddr(addr);
        let pte = self.page_table.small_entries_from(va.floor())?.first()?;
        if !pte.is_valid() || !pte.is_user() || !pte.is_access() || !pte.is_readable()
            || !pte.is_writable() || !pte.is_dirty() { return None; }
        Some((pte.ppn().start_addr() + va.page_offset()).get_ptr::<u8>() as usize)
    }

    /// Return the prefix that must actually be copied from this verified
    /// UP input. Only skip a suffix whose current PTEs all name the exact
    /// read-only zero page. The VM guard remains held through consumption.
    /// Comparing the backing static avoids lazy allocation on the trap path.
    #[cfg(not(feature = "smp"))]
    #[inline(never)]
    pub(crate) fn nonzero_prefix(&self, src: &[u8]) -> usize {
        let start = src.as_ptr() as usize;
        let mut len = src.len();
        let zero = PhysAddr(&ZERO_PAGE as *const _ as usize & !Constant::KERNEL_ADDR_SPACE.start).floor();
        while len >= 512 {
            let last = start + len - 1;
            let Some(pte) = self.page_table.small_entries_from(VirtAddr(last).floor())
                .and_then(|entries| entries.first()) else { break; };
            if pte.ppn() != zero || !pte.is_valid() || !pte.is_user()
                || !pte.is_readable() || pte.is_writable() || !pte.is_access() { break; }
            len = (last & !(PAGE_SIZE - 1)).saturating_sub(start);
        }
        len
    }

    /// Use the kernel alias for one already accessible RAM page. The caller
    /// holds the VM lock for the entire transfer. Reject COW destinations
    /// and incomplete mappings so the full trap can resolve them first.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub(crate) fn resident_buffer(&self, addr: usize, len: usize, write: bool) -> Option<usize> {
        if addr == 0 || addr >= Constant::USER_ADDR_SPACE.end
            || len > PAGE_SIZE - addr % PAGE_SIZE { return None; }
        let va = VirtAddr(addr);
        let pte = self.page_table.small_entries_from(va.floor())?.first()?;
        if !pte.is_valid() || !pte.is_user() || !pte.is_access()
            || if write { !pte.is_writable() || !pte.is_dirty() } else { !pte.is_readable() }
        { return None; }
        Some((pte.ppn().start_addr() + va.page_offset()).get_ptr::<u8>() as usize)
    }

    /// For scans that never cross a page without checking again. Validate
    /// the original integer before canonicalization can discard upper bits.
    #[inline(always)]
    pub(crate) fn ensure_read_page(&mut self, addr: usize) -> Result<(), ()> {
        if addr >= Constant::USER_ADDR_SPACE.end {
            return Err(());
        }
        let vpn = VirtAddr(addr).floor();
        if self.verified_read.iter().any(|r| r.contains(&vpn.0)) {
            return Ok(());
        }
        self.verify_pages(vpn, vpn + 1, PageFaultAccessType::READ)
    }

    /// Validate the page of a naturally aligned word. The caller must
    /// ensure the store fits within this page. A read hit is insufficient
    /// here because a fork may have made this mapping copy-on-write.
    #[inline(always)]
    pub(crate) fn ensure_write_page(&mut self, addr: usize) -> Result<(), ()> {
        if addr >= Constant::USER_ADDR_SPACE.end {
            return Err(());
        }
        let vpn = VirtAddr(addr).floor();
        if self.verified_write.iter().any(|r| r.contains(&vpn.0)) {
            return Ok(());
        }
        self.verify_pages(vpn, vpn + 1, PageFaultAccessType::WRITE)
    }

    #[inline]
    pub fn ensure_access(&mut self, va: VirtAddr, len: usize, access_type: PageFaultAccessType) -> Result<(), ()> {
        let limit = Constant::USER_ADDR_SPACE.end;
        if va.0 >= limit || len > limit - va.0 {
            return Err(());
        }
        if len == 0 {
            return Ok(());
        }
        // The exclusive end may itself be USER_ADDR_SPACE.end. Avoid
        // passing it through a canonicalizing VirtAddr addition. The
        // range check above bounds the sum and the last byte is in user VA.
        let cur = VirtPageNum(va.0 >> Constant::PAGE_SIZE_BITS);
        let end = VirtPageNum(((va.0 + len - 1) >> Constant::PAGE_SIZE_BITS) + 1);
        if access_type == PageFaultAccessType::READ || access_type == PageFaultAccessType::WRITE {
            let cached = if access_type == PageFaultAccessType::WRITE {
                &self.verified_write
            } else {
                &self.verified_read
            };
            if cached.iter().any(|r| r.start <= cur.0 && end.0 <= r.end) {
                return Ok(());
            }
        }
        self.verify_pages(cur, end, access_type)
    }

    #[inline]
    fn remember_verified(&mut self, first: usize, end: usize, write: bool) {
        let slots = if write { &mut self.verified_write } else { &mut self.verified_read };
        // Only touching or overlapping intervals can be merged.
        for range in slots.iter_mut() {
            if range.start <= end && first <= range.end {
                range.start = range.start.min(first);
                range.end = range.end.max(end);
                return;
            }
        }
        slots[1] = core::mem::replace(&mut slots[0], first..end);
    }

    // Keep the hit path small. Only a miss walks page tables or faults pages in.
    #[inline(never)]
    fn verify_pages(&mut self, mut cur: VirtPageNum, end: VirtPageNum, access_type: PageFaultAccessType) -> Result<(), ()> {
        let write = access_type.contains(PageFaultAccessType::WRITE);
        if access_type == PageFaultAccessType::READ || access_type == PageFaultAccessType::WRITE {
            let first = cur.0;
            // A short syscall argument often misses both range hints after
            // switching stacks. Resolve one resident base page without a
            // multi-page walk. Non-leaf misses (including huge mappings),
            // write protection and COW retain the normal fault path.
            #[cfg(not(feature = "smp"))]
            if end.0 == first + 1 {
                if let Some(entries) = self.page_table.small_entries_from(cur) {
                    let pte = &entries[0];
                    if pte.is_valid() && pte.is_user() && pte.is_access()
                        && if write { pte.is_writable() && pte.is_dirty() } else { pte.is_readable() }
                    {
                        // Stack arguments frequently alternate between input
                        // and output. Reuse this translation only if the other
                        // permission was independently established. In
                        // particular, a read of a COW page cannot prime a
                        // write, and LoongArch supports non-readable pages.
                        let other = if write { pte.is_readable() }
                            else { pte.is_writable() && pte.is_dirty() };
                        if other {
                            let hints = if write { &mut self.verified_read } else { &mut self.verified_write };
                            // Opportunistic fills must not evict either live
                            // range or duplicate the hot entry. Invalidation
                            // is identical to a normal single-page hit.
                            if hints[1].is_empty() && !hints[0].contains(&first) {
                                hints[1] = first..end.0;
                            } else if hints[0].is_empty() && !hints[1].contains(&first) {
                                hints[0] = first..end.0;
                            }
                        }
                        let slot = if write { &mut self.verified_write } else { &mut self.verified_read };
                        // Do not evict a run when extending it by a page.
                        if slot[0].end == first && slot[0].start < first {
                            slot[0].end = end.0;
                        } else {
                            slot[1] = core::mem::replace(&mut slot[0], first..end.0);
                        }
                        return Ok(());
                    }
                }
            }
            while let Some(fault_vpn) = self.page_table.first_fault_vpn(cur, end, write) {
                self.handle_page_fault(fault_vpn.start_addr(), access_type)?;
                cur = VirtPageNum(fault_vpn.0 + 1);
            }
            self.remember_verified(first, end.0, write);
            return Ok(());
        }
        for vpn in cur..end {
            if let Some((pte, _)) = self.page_table.find_pte(vpn) {
                let flags = pte.flags();
                if pte.is_valid() && flags.contains(MapPerm::U) && access_type.can_access(flags)
                    && pte.is_access() && (!write || pte.is_dirty())
                {
                    continue;
                }
            }
            // Resolve lazy mappings, first writes and COW with VMA checks.
            self.handle_page_fault(vpn.start_addr(), access_type)?;
        }
        Ok(())
    }

    pub fn ensure_access_in_lock(mutex: &SpinRwMutex<Self, impl MutexSupport>, va: VirtAddr, len: usize, access_type: PageFaultAccessType) -> Result<(), ()> {
        if va.0 >= Constant::USER_ADDR_SPACE.end {
            return Err(());
        }
        let mut vpn = va.floor();
        let end = (va+len).ceil();
        while vpn < end {
            if access_type.contains(PageFaultAccessType::WRITE) {
                let ret = unsafe { 
                    hal::trap::try_write_user(vpn.start_addr().0 as *mut u8)
                };
                if ret.is_ok() {
                    vpn += 1;
                    continue;
                }
            } else if access_type.contains(PageFaultAccessType::READ) {
                let ret = unsafe { 
                    hal::trap::try_read_user(vpn.start_addr().0 as *mut u8)
                };
                if ret.is_ok() {
                    vpn += 1;
                    continue;
                }
            }
            let rself = mutex.rlock();
            if let Some(area) = rself.areas.get(vpn) {
                let mut fault = false;
                for vpn in vpn..end.min(area.range_vpn().end) {
                    if !area.access_no_fault(vpn, access_type) {
                        fault = true;
                        break;
                    }
                }
                if !fault {
                    vpn = area.range_vpn().end;
                    continue;
                }
            } else {
                return Err(())
            }
            let mut wself = match rself.upgrade() {
                Some(v) => v,
                None => mutex.wlock()
            };
            let vm = &mut wself.deref_mut();
            if let Some(area) = vm.areas.get_mut(vpn) {
                for vpn in vpn..end.min(area.range_vpn().end) {
                    if !area.access_no_fault(vpn, access_type) {
                        area.handle_page_fault(&mut vm.page_table, vpn, access_type)?;
                    }
                }
            } else {
                return Err(())
            }
        }
        return Ok(());
    }

    /// Resolve a single already-checked scalar in ordinary private RAM.
    /// Valid only through an uninterrupted UP userspace return. In particular
    /// a user fault, kernel entry, scheduler handoff or signal ends the lease.
    #[cfg(not(feature = "smp"))]
    pub(crate) fn repeat_word(&self, addr: usize, len: usize, write: bool) -> Option<usize> {
        if len == 0 || len > PAGE_SIZE || addr == 0 || addr >= Constant::USER_ADDR_SPACE.end
            || len > Constant::USER_ADDR_SPACE.end - addr { return None; }
        let first = self.repeat_page(addr, write)?;
        let available = PAGE_SIZE - addr % PAGE_SIZE;
        if len > available {
            // stat and sigaction may straddle a boundary. The assembly
            // accepts a single direct-map address, so validate both
            // private pages independently and require physical adjacency.
            let next = self.repeat_page(addr + available, write)?;
            if first.checked_add(available)? != next { return None; }
        }
        Some(first)
    }

    #[cfg(not(feature = "smp"))]
    #[inline]
    fn repeat_page(&self, addr: usize, write: bool) -> Option<usize> {
        let va = VirtAddr(addr);
        let vpn = va.floor();
        let area = self.areas.get(vpn)?;
        if area.map_flags.contains(MapFlags::SHARED) || area.vma_type == UserVmAreaType::Mmap {
            return None;
        }
        let (pte, _) = self.page_table.find_pte(vpn)?;
        if !pte.is_valid() || !pte.is_user() || !pte.is_access()
            || if write { !pte.is_writable() || !pte.is_dirty() } else { !pte.is_readable() }
        {
            return None;
        }
        let frame = area.frames.get(&vpn)?;
        if pte.ppn() != frame.range_ppn.start || write && frame.get_owners() != 1 {
            return None;
        }
        Some((pte.ppn().start_addr() + va.page_offset()).get_ptr::<u8>() as usize)
    }

    pub fn translate_vpn(&self, vpn: VirtPageNum) -> Option<PhysPageNum> {
        self.get_page_table().translate_vpn(vpn)
    }

    pub fn translate_va(&self, va: VirtAddr) -> Option<PhysAddr> {
        self.get_page_table().translate_va(va)
    }

    pub fn clear(&mut self) {
        self.invalidate_verified_cache();
        self.areas.iter_mut().for_each(|(_, vma)| {
            vma.frames.clear();
        });
    }
}

impl UserVmSpace {
    fn find_heap(&mut self) -> Option<&mut UserVmArea> {
        self.areas.get_mut(self.brk.end.ceil() - 1).and_then(|vma| {
            if vma.vma_type != UserVmAreaType::Heap {
                None
            } else {
                Some(vma.as_mut())
            }
        })
    }

    fn load_dl_interp_if_needed<T: Reader + ?Sized>(&mut self, elf: &xmas_elf::ElfFile<'_, T>) -> Result<Option<(usize, usize)>, SysError> {
        let elf_header = elf.header;
        let ph_count = elf_header.pt2.ph_count();
        // PT_INTERP is the executable ABI. Section names are optional
        // and looking them up faults in unrelated pages at the end of ELF.
        let mut interp = None;
        for i in 0..ph_count {
            let ph = elf.program_header(i).map_err(|_| SysError::ENOEXEC)?;
            if ph.get_type().map_err(|_| SysError::ENOEXEC)? == xmas_elf::program::Type::Interp {
                let len = ph.file_size() as usize;
                if !(2..=4096).contains(&len) { return Err(SysError::ENOEXEC); }
                let bytes = elf.input.read(ph.offset() as usize, len);
                let path = bytes.strip_suffix(&[0]).ok_or(SysError::ENOEXEC)?;
                if path.is_empty() || path.contains(&0) { return Err(SysError::ENOEXEC); }
                interp = Some(core::str::from_utf8(path).map_err(|_| SysError::ENOEXEC)?);
                break;
            }
        }
        let interp = match interp {
            Some(path) => path,
            None if elf_header.pt2.type_().as_type() == xmas_elf::header::Type::SharedObject => "/lib/libc.so",
            None => return Ok(None),
        };
        log::debug!("[load_dl] interp {}", interp);

        let interp_file;
        let dentry = global_find_dentry(interp)?;
        if dentry.is_negative() {
            log::warn!("[load_dl] missing dl {}", interp);
            return Err(SysError::ENOENT);
        }
        // log::info!("find symlink: {}, mode: {:?}", dentry.path(), dentry.inode().unwrap().inode_inner().mode);
        // assert link depth <= 1
        let dentry = if dentry.inode().unwrap().inode_type() == InodeMode::LINK {
            let inode = dentry.inode().unwrap();
            let follow_path = inode.readlink()?;
            global_find_dentry(&follow_path)?
        } else {
            dentry
        };
        
        // log::info!("follow symlink to {}", dentry.path());
        interp_file = dentry.open(OpenFlags::empty()).ok_or(SysError::EACCES)?;

        let reader = FileReader::new(interp_file.clone()).map_err(|_| SysError::ENOEXEC)?;
        let interp_elf = xmas_elf::ElfFile::new(&reader).map_err(|_| SysError::ENOEXEC)?;
        self.map_elf(&interp_elf, Some(interp_file), Constant::DL_INTERP_OFFSET.into());

        Ok(Some((Constant::DL_INTERP_OFFSET, interp_elf.header.pt2.entry_point() as usize + Constant::DL_INTERP_OFFSET)))
    }
}

impl Drop for UserVmSpace {
    fn drop(&mut self) {
        if self.page_table.enabled() {
            let kernel_space = KVMSPACE.lock();
            #[cfg(target_arch = "loongarch64")]
            unsafe {
                kernel_space.get_page_table().enable_low();
            }
            kernel_space.enable();
        }
        free_asid(self.asid);
        // The last VM owner is gone and no translation can be used
        // again. Reclaim large anonymous working sets in batches. Never
        // detach a frozen map here: another process can own the array.
        #[cfg(not(feature = "smp"))]
        {
            let mut credit = crate::mm::allocator::exit_scrub_budget();
            for (_, area) in self.areas.iter_mut() {
                if !area.file.is_none() || !area.map_flags.is_empty()
                    || !matches!(area.vma_type, UserVmAreaType::Heap | UserVmAreaType::Mmap)
                { continue; }
                if let Resident::Linear { slots, live, .. } = &mut area.frames {
                    if *live < 128 { continue; }
                    crate::mm::allocator::release_exited(slots, &mut credit, zero_anon_frame);
                    *live = 0;
                    Resident::trim_vacant(slots, 0);
                }
            }
        }
    }
}

#[allow(missing_docs, unused)]
impl UserVmArea {

    pub fn range_vpn(&self) -> Range<VirtPageNum> {
        self.range_va.start.floor()..self.range_va.end.ceil()
    }

    fn copy_data(&mut self, page_table: &PageTable, data: &[u8], pg_offset: usize) {
        let mut range = self.range_vpn();
        range.start += pg_offset;
        for (vpn, src) in range.zip(data.chunks(Constant::PAGE_SIZE)) {
            let ppn;
            if let Some(_ppn) = page_table.translate_vpn(vpn) {
                ppn = _ppn;
            } else {
                let frame = FrameAllocator.alloc_tracker(1).unwrap();
                ppn = frame.range_ppn.start;
                self.frames.insert(vpn, StrongArc::new(frame));
            }
            let dst = &mut ppn
                    .start_addr()
                    .get_mut::<[u8; Constant::PAGE_SIZE]>();
            crate::utils::fast_copy(&mut dst[..src.len()], src);
            crate::utils::fast_zero(&mut dst[src.len()..]);
        }
    }

    fn split_off(&mut self, p: VirtPageNum) -> Self {
        let new_offset = self.offset + (p.0 - self.range_vpn().start.0) * Constant::PAGE_SIZE;
        let new_len = if new_offset - self.offset > self.len {
            0
        } else {
            self.len - (new_offset - self.offset)
        };
        self.len -= new_len;

        let ret = Self {
            range_va: p.start_addr()..self.range_va.end,
            frames: if p == self.range_vpn().start {
                core::mem::take(&mut self.frames)
            } else if matches!(self.frames, Resident::Linear { live: 0, .. }) {
                Resident::linear()
            } else {
                self.frames.split_off(&p)
            },
            map_perm: self.map_perm,
            vma_type: self.vma_type,
            file: self.file.clone(),
            memfd_mapping: self.memfd_mapping.clone(),
            offset: new_offset,
            map_flags: self.map_flags,
            len: new_len

        };
        self.range_va = self.range_va.start..p.start_addr();
        ret
    }

    fn alloc_frames(&mut self) {
        for vpn in self.range_vpn() {
            let frame = FrameAllocator.alloc_tracker(1).unwrap();
            self.frames.insert(vpn, StrongArc::new(frame));
        }
    }

    fn map(&mut self, page_table: &mut PageTable) {
        if self.map_perm.contains(MapPerm::W) { self.frames.detach(); }
        let private = !self.map_flags.contains(MapFlags::SHARED);
        page_table.map_small_pages(
            self.frames.iter().map(|(vpn, frame)| {
                (vpn, frame.range_ppn.start, private && frame.get_owners() > 1)
            }),
            self.map_perm,
        );
    }

    fn unmap(&self, page_table: &mut PageTable, asid: usize) {
        if self.frames.is_empty() {
            return;
        }
        // A short anonymous mapping often contains just the allocator's
        // first page. Keep the owner pinned through invalidation.
        if let Resident::Linear { base, slots, live: 1 } = &self.frames {
            if slots.first().is_some_and(Option::is_some) {
                let vpn = VirtPageNum(*base);
                let _ = page_table.unmap(vpn);
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                return;
            }
        }
        // Keep frames pinned until all stale translations have been removed.
        let batch = !cfg!(feature = "smp") && self.frames.len() >= 4;
        if !batch {
            for vpn in self.frames.keys() {
                let _ = page_table.unmap(vpn);
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
            }
        }
        if batch {
            self.visit_resident(page_table, |pte| pte.bits = 0);
            unsafe {
                if asid != 0 {
                    Instruction::tlb_flush_asid(asid);
                } else {
                    Instruction::tlb_flush_all();
                }
            }
        }
    }

    // Detach a linear suffix in place. A slot is still the owner of its
    // frame until all stale translations have been invalidated. Under the
    // exclusive VM lock the same resident invariant as whole-area unmap
    // applies, including holes left by an earlier MADV_DONTNEED.
    #[cfg(not(feature = "smp"))]
    fn discard_tail(&mut self, table: &mut PageTable, asid: usize, start: VirtPageNum) -> bool {
        let Resident::Linear { base, slots, live } = &mut self.frames else { return false; };
        let lo = start.0.saturating_sub(*base);
        if lo >= slots.len() { return true; }
        let tail = &mut slots[lo..];
        // For a small shrink keep the same individual invalidations as
        // unmap(), without allocating a temporary suffix VMA/owner array.
        // The entire tail remains pinned until the last invalidation.
        if tail.len() < 4 {
            let mut retired = 0;
            for (i, slot) in tail.iter().enumerate() {
                if slot.is_none() { continue; }
                let vpn = VirtPageNum(*base + lo + i);
                let _ = table.unmap(vpn);
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                retired += 1;
            }
            if retired != 0 {
                crate::mm::allocator::release_detached(tail);
                *live -= retired;
            }
            Resident::trim_vacant(slots, lo);
            return true;
        }
        if *live < 4 { return false; }
        *live -= Self::detach_linear(table, asid, VirtPageNum(*base + lo), tail);
        Resident::trim_vacant(slots, lo);
        true
    }

    #[cfg(not(feature = "smp"))]
    fn detach_linear(
        table: &mut PageTable, asid: usize, first: VirtPageNum,
        entries: &mut [Option<StrongArc<FrameTracker>>],
    ) -> usize {
        let mut retired = 0;
        table.visit_resident_slots(first, entries, |pte| {
            pte.bits = 0;
            retired += 1;
        });
        if retired != 0 {
            unsafe {
                if asid != 0 {
                    Instruction::tlb_flush_asid(asid);
                } else {
                    Instruction::tlb_flush_all();
                }
            }
            crate::mm::allocator::release_detached(entries);
        }
        retired
    }

    fn visit_resident(&self, table: &mut PageTable, apply: impl FnMut(&mut PageTableEntry)) {
        match self.frames.view() {
            Resident::Frozen(_) => unreachable!(),
            Resident::Linear { base, slots, live } => {
                if *live != 0 {
                    table.visit_resident_slots(VirtPageNum(*base), slots, apply);
                }
            }
            Resident::Tree(tree) => table.visit_small_pages(tree.keys().copied(), apply),
        }
    }

    fn clone_cow(&mut self, page_table: &mut PageTable) -> (Self, bool) {
        let mut write_protected = false;
        let private = !self.map_flags.contains(MapFlags::SHARED);
        // A frozen index only contains protected private frames. Fork
        // never grants write access to these PTEs, and any page fault,
        // mprotect or remap granting it detaches first. A second fork can
        // therefore skip the entire parent PTE walk for an untouched area.
        if private && self.map_perm.contains(MapPerm::W)
            && !matches!(self.frames, Resident::Frozen(_))
        {
            #[cfg(not(feature = "smp"))]
            self.visit_resident(page_table, |pte| {
                if pte.is_writable() {
                    pte.set_writable(false).set_dirty(false);
                    write_protected = true;
                }
            });
            #[cfg(feature = "smp")]
            for vpn in self.frames.keys() {
                let (pte, _) = page_table.find_pte(vpn).unwrap();
                pte.set_writable(false).set_dirty(false);
                write_protected = true;
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
            }
        }
        // Pin the resident index, not the page table. The parent is
        // already write protected and the child builds its own PTEs.
        // Leave stacks and anonymous mmap buffers eager: writes directly
        // after fork and page exchange with streams are common there.
        #[cfg(not(feature = "smp"))]
        if private {
            // Bound the deferred cost of the first write to one leaf's
            // worth of slot references. Keep sparse/large writable areas
            // eager so a single write never clones an unbounded tree.
            let small_private = matches!(self.vma_type, UserVmAreaType::Data | UserVmAreaType::Heap)
                && matches!(&self.frames, Resident::Linear { slots, .. } if slots.len() <= 512);
            if small_private || self.file.is_file() && !self.map_perm.contains(MapPerm::W) {
                self.frames.freeze();
            }
        }
        (Self {
            range_va: self.range_va.clone(), 
            frames: self.frames.clone(), 
            map_perm: self.map_perm.clone(), 
            vma_type: self.vma_type.clone(),
            file: self.file.clone(),
            memfd_mapping: self.memfd_mapping.clone(),
            map_flags: self.map_flags.clone(),
            offset: self.offset,
            len: self.len
        }, write_protected)
    }

    pub fn shrink(&mut self, size: usize) {
        if size == 0 {
            return;
        }
        self.split_off((self.range_va.end - size).floor());
    }

    pub fn move_frames_to(&mut self, other: &mut Self) {
        self.frames.detach();
        let self_start =  self.range_va.start.floor();
        let other_start = other.range_va.start.floor();
        // mremap already detached the source PTEs. Move the entire dense
        // ownership array, including holes and COW references, by changing
        // its origin. A retained DONTUNMAP source starts empty.
        if other.frames.is_empty() {
            if let Resident::Linear { base, live, .. } = &mut self.frames {
                if *live == 0 { return; }
                *base = other_start.0 + (*base - self_start.0);
                other.frames = core::mem::replace(&mut self.frames, Resident::linear());
                return;
            }
        }
        for (vpn, frame) in core::mem::take(&mut self.frames).into_entries() {
            let new_vpn = other_start + (vpn.0 - self_start.0);
            other.frames.insert(new_vpn, frame);
        }
    }

    pub fn handle_page_fault(&mut self, 
        page_table: &mut PageTable, 
        vpn: VirtPageNum,
        access_type: PageFaultAccessType
    ) -> Result<(), ()> {
        if !access_type.can_access(self.map_perm) {
            log::debug!(
                "[VmArea::handle_page_fault] permission not allowed, perm:{:?}",
                self.map_perm
            );
            return Err(());
        }
        // First writes in a private area need no COW lookup when
        // both the resident slot and the hardware entry are empty.
        // Keep fault-around for a sequential run in a wider mapping.
        if access_type == PageFaultAccessType::WRITE && self.file.is_none()
            && !self.map_flags.contains(MapFlags::SHARED)
            && (matches!(self.vma_type, UserVmAreaType::Heap | UserVmAreaType::Mmap)
                || cfg!(not(feature = "smp")) && self.vma_type == UserVmAreaType::Stack)
            && (self.frames.len() < 3 || vpn + 1 == self.range_va.end.ceil()
                || isolated_touch(&self.frames, vpn))
            && try_private_write(self, page_table, vpn)
        {
            return Ok(());
        }
        match page_table.find_pte(vpn).map(|(pte, i)| (pte, PageLevel::from(i)) ) {
            Some((pte, _)) if pte.is_valid() => {
                let flags = pte.flags();
                if !flags.contains(MapPerm::U) {
                    return Err(());
                }
                // A sibling may have resolved this fault before we acquired the VM lock.
                // Honor both VMA and PTE permissions, then retry with a fresh local translation.
                if access_type.can_access(flags) {
                    pte.set_access(true);
                    if access_type.contains(PageFaultAccessType::WRITE) {
                        pte.set_dirty(true);
                    }
                    unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                    return Ok(());
                }
                if !access_type.contains(PageFaultAccessType::WRITE) {
                    return Err(());
                }
                if self.map_flags.contains(MapFlags::SHARED) {
                    pte.set_writable(true);
                    pte.set_dirty(true);
                    unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                    return Ok(());
                }
                let old_frame = self.frames.get_mut(&vpn).ok_or(())?;
                if old_frame.get_owners() > 1 {
                    // Acquire the owner before publishing a different PPN.
                    // An exhausted owner pool or heap leaves both the old
                    // translation and its reference intact on failure.
                    let replacement = if old_frame.range_ppn.start == ZERO_PAGE_ARC.range_ppn.start {
                        demand_zero_owner().ok_or(())?
                    } else {
                        let frame = frames_alloc(1).ok_or(())?;
                        crate::utils::fast_copy(frame.range_ppn.get_slice_mut(), old_frame.range_ppn.get_slice());
                        crate::mm::allocator::try_page_owner(frame).ok_or(())?
                    };
                    pte.set_ppn(replacement.range_ppn.start);
                    *old_frame = replacement;
                }
                pte.set_writable(true);
                pte.set_dirty(true);
                unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
                Ok(())
            }
            _ => {
                // A missing page will be inserted by the lazy handler.
                // Restore the original linear/tree representation before
                // it decides on prefill, without touching any sibling.
                self.frames.detach();
                let ret = match self.vma_type {
                    UserVmAreaType::Data =>
                        UserDataHandler::handle_lazy_page_fault(self, page_table, vpn, access_type),
                    UserVmAreaType::Stack =>
                        UserStackHandler::handle_lazy_page_fault(self, page_table, vpn, access_type),
                    UserVmAreaType::Heap =>
                        UserHeapHandler::handle_lazy_page_fault(self, page_table, vpn, access_type),
                    UserVmAreaType::Mmap =>
                        UserMmapHandler::handle_lazy_page_fault(self, page_table, vpn, access_type)
                };
                ret
            }
        }
    }

    pub fn check_back_contiguous(&self, back: &Self) -> bool {
        if self.range_va.end != back.range_va.start {
            return false;
        }
        if self.vma_type != back.vma_type {
            return false;
        }
        if self.map_perm != back.map_perm {
            return false;
        }
        if self.map_flags != back.map_flags {
            return false;
        }
        if self.file != back.file {
            return false;
        }
        if self.offset + self.len != back.offset {
            return false;
        }
        return true;
    }

    pub fn push_back_unchecked(&mut self, mut back: Self) {
        self.range_va.end = back.range_va.end;
        self.len += back.len;
        self.frames.append(&mut back.frames);
    }

    pub fn push_back(&mut self, back: Self) -> Result<(), Self> {
        if !self.check_back_contiguous(&back) {
            return Err(back);
        }
        self.push_back_unchecked(back);
        Ok(())
    }

    fn access_no_fault(&self, vpn: VirtPageNum, access_type: PageFaultAccessType) -> bool {
        if let Some(frame) = self.frames.get(&vpn) {
            if access_type.contains(PageFaultAccessType::WRITE) && !self.map_flags.contains(MapFlags::SHARED){
                false
            } else {
                true
            }
        } else {
            false
        }
    }
}

impl Clone for UserVmArea {
    fn clone(&self) -> Self {
        let frames;
        if !self.map_flags.contains(MapFlags::SHARED) {
            let mut new_frames = Resident::default();
            for (vpn, frame) in self.frames.iter() {
                let new_frame = FrameAllocator.alloc_tracker(frame.range_ppn.clone().count()).unwrap();
                crate::utils::fast_copy(new_frame.range_ppn.get_slice_mut(), frame.range_ppn.get_slice());
                new_frames.insert(vpn, StrongArc::new(new_frame));
            }
            frames = new_frames;
        } else {
            frames = self.frames.clone();
        }
        Self { 
            range_va: self.range_va.clone(), 
            vma_type: self.vma_type.clone(), 
            map_perm: self.map_perm.clone(), 
            frames,
            file: self.file.clone(),
            memfd_mapping: self.memfd_mapping.clone(),
            map_flags: self.map_flags.clone(),
            offset: self.offset,
            len: self.len
        }
    }
}

trait UserLazyFaultHandler {
    #[allow(unused_variables)]
    fn handle_lazy_page_fault(
        vma: &mut UserVmArea,
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
    ) -> Result<(), ()> {
        Err(())
    }
}

#[repr(C, align(4096))]
struct ZeroPage([u8; 4096]);

static ZERO_PAGE: ZeroPage = ZeroPage([0u8; 4096]);

lazy_static::lazy_static!{
    static ref ZERO_PAGE_ARC: StrongArc<FrameTracker> = {
        let ppn = PhysAddr(&ZERO_PAGE as *const _ as usize & !Constant::KERNEL_ADDR_SPACE.start).floor();
        StrongArc::new(
            FrameTracker::new_in(ppn..ppn+1, FrameAllocator)
        )
    };
}

/// tool structure
struct PageFaultProcessor;

#[allow(unused)]
impl PageFaultProcessor {
    /// map zero page
    fn map_zero_page(
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
        perm: MapPerm,
        frames: &mut Resident,
        flush_tlb: bool,
    ) -> Result<(), ()> {
        if access_type.contains(PageFaultAccessType::WRITE) {
            let frame = demand_zero_owner().ok_or(())?;
            let pte = page_table
                    .map(vpn, frame.range_ppn.start, perm, PageLevel::Small)
                    .expect("vpn is already mapped");
            pte.set_dirty(true);
            frames.insert(vpn, frame);
        } else { // zero page optimize
            let mut new_perm = perm;
            new_perm.remove(MapPerm::W);
            let pte = page_table
                    .map(vpn, ZERO_PAGE_ARC.range_ppn.start, new_perm, PageLevel::Small)
                    .expect("vpn is already mapped");
            frames.insert(vpn, ZERO_PAGE_ARC.clone());
        }
        // LA64 refills a pair, including a possibly invalid sibling.
        // RISC-V Sv39 hardware never caches V=0 PTEs, so skipping sfence.vma avoids TB exits.
        #[cfg(target_arch = "loongarch64")]
        if flush_tlb {
            unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
        }
        #[cfg(not(target_arch = "loongarch64"))]
        let _ = flush_tlb;
        Ok(())
    }

    /// map private file
    fn map_private_file(
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
        file: &Arc<dyn File>,
        offset: usize,
        len: usize,
        perm: MapPerm,
        frames: &mut Resident,
    ) -> Result<(), ()> {
        let inode = file.inode().map_err(|_| ())?;
        if len < Constant::PAGE_SIZE {
            let new_frame = FrameAllocator.alloc_tracker(1).ok_or(())?;
            let data = new_frame.range_ppn.get_slice_mut::<u8>();
            let page = match inode.read_page_at(offset) {
                Some(page) => page,
                None => { 
                    log::error!("[map_private_file] no page");
                    return Err(());
                }
            };
            crate::utils::fast_zero(&mut data[len..]);
            crate::utils::fast_copy(&mut data[..len], &page.get_slice()[..len]);
            let pte = page_table
                .map(vpn, new_frame.range_ppn.start, perm, PageLevel::Small)
                .expect("vpn is already mapped");
            if access_type.contains(PageFaultAccessType::WRITE) {
                pte.set_dirty(true);
            }
            frames.insert(vpn, StrongArc::new(new_frame));
        } else {
            if access_type.contains(PageFaultAccessType::WRITE) {
                let new_frame = FrameAllocator.alloc_tracker(1).ok_or(())?;
                let page = match inode.read_page_at(offset) {
                    Some(page) => page,
                    None => { 
                        log::error!("[map_private_file] no page");
                        return Err(());
                    }
                };
                let data = new_frame.range_ppn.get_slice_mut::<u8>();
                crate::utils::fast_copy(data, page.get_slice());
                let pte = page_table
                    .map(vpn, new_frame.range_ppn.start, perm, PageLevel::Small)
                    .expect("vpn is already mapped");
                pte.set_dirty(true);
                frames.insert(vpn, StrongArc::new(new_frame));
            } else {
                let page = match inode.read_page_at(offset) {
                    Some(page) => page,
                    None => { 
                        log::error!("[map_private_file] no page");
                        return Err(());
                    }
                };
                let mut new_perm = perm;
                new_perm.remove(MapPerm::W);
                let pte = page_table
                    .map(vpn, page.ppn(), new_perm, PageLevel::Small)
                    .expect("vpn is already mapped");
                frames.insert(vpn, page.frame());
            }
        }
        #[cfg(target_arch = "loongarch64")]
        unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
        Ok(())
    }

    /// map shared file
    fn map_shared_file(
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
        file: &Arc<dyn File>,
        offset: usize,
        perm: MapPerm,
        frames: &mut Resident,
    ) -> Result<(), ()> {
        let inode = file.inode().map_err(|_|())?;
        // share file mapping
        let page = match inode.read_page_at(offset) {
            Some(page) => page,
            None => { 
                log::error!("[map_shared_file] no page");
                return Err(());
            }
        };
        // map a single page
        let pte = page_table
            .map(vpn, page.ppn(), perm, PageLevel::Small)
            .expect("vpn is already mapped");
        if access_type.contains(PageFaultAccessType::WRITE) {
            pte.set_dirty(true);
            page.set_dirty();
        }
        frames.insert(vpn, page.frame());
        #[cfg(target_arch = "loongarch64")]
        unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
        Ok(())
    }

    fn map_shared_memory(
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
        shm: Arc<sysv::ShmObj>,
        offset: usize,
        perm: MapPerm,
        frames: &mut Resident
    ) -> Result<(), ()> {
        // share file mapping
        let page = match shm.read_page_at(offset) {
            Some(page) => page,
            None => { 
                log::error!("[map_shared_memory] no page");
                return Err(());
            }
        };
        // map a single page
        let pte = page_table
            .map(vpn, page.ppn(), perm, PageLevel::Small)
            .expect("vpn is already mapped");
        if access_type.contains(PageFaultAccessType::WRITE) {
            pte.set_dirty(true);
            page.set_dirty();
        }
        frames.insert(vpn, page.frame());
        #[cfg(target_arch = "loongarch64")]
        unsafe { Instruction::tlb_flush_addr(vpn.start_addr().0); }
        Ok(())
    }
}

/// User Data Page Fault Handler
struct UserDataHandler;
/// User Mmap Page Fault Handler
struct UserMmapHandler;
/// User Stack Page Fault Handler
struct UserStackHandler;
/// User Heap Page Fault Handler
struct UserHeapHandler;
/// Cow Page Fault Handler

#[allow(missing_docs, unused)]
impl UserLazyFaultHandler for UserDataHandler {
    fn handle_lazy_page_fault(
            vma: &mut UserVmArea,
            page_table: &mut PageTable,
            vpn: VirtPageNum,
            access_type: PageFaultAccessType,
        ) -> Result<(), ()> {
        if let UserVmFile::File(file) = &vma.file {
            assert_eq!(vma.offset % Constant::PAGE_SIZE, 0);
            let area_offset = (vpn.0 - vma.range_va.start.floor().0) * Constant::PAGE_SIZE;
            if area_offset < vma.len {
                let offset = vma.offset + area_offset;
                let len = Constant::PAGE_SIZE.min(vma.len - area_offset);
                PageFaultProcessor::map_private_file(
                    page_table, vpn, access_type, file, offset, len,
                    vma.map_perm, &mut vma.frames,
                )?;
                // ELF text tends to fault in clusters on repeated exec.
                // Exclude writable segments, partial pages (BSS zero-fill),
                // and new table leaves. Keep the window small for sparse code.
                if vma.map_perm.contains(MapPerm::X) && !vma.map_perm.contains(MapPerm::W) {
                    let complete = (vma.len - area_offset) / PAGE_SIZE;
                    let run = complete.min(8).min(512 - (vpn.0 & 511));
                    let end = (vpn.0 + run).min(vma.range_va.end.floor().0);
                    if end > vpn.0 + 1 {
                        map_resident_neighbors(&mut vma.frames, page_table, file, vpn, offset, end, vma.map_perm);
                    }
                }
                Ok(())
            } else {
                PageFaultProcessor::map_zero_page(
                    page_table, 
                    vpn, 
                    access_type, 
                    vma.map_perm, 
                    &mut vma.frames,
                    true,
                )
            }
        } else {
            PageFaultProcessor::map_zero_page(
                page_table, 
                vpn, 
                access_type, 
                vma.map_perm, 
                &mut vma.frames,
                true,
            )
        }
    }
}

impl UserLazyFaultHandler for UserStackHandler {
    fn handle_lazy_page_fault(
            vma: &mut UserVmArea,
            page_table: &mut PageTable,
            vpn: VirtPageNum,
            access_type: PageFaultAccessType,
        ) -> Result<(), ()> {
        PageFaultProcessor::map_zero_page(page_table, vpn, access_type, vma.map_perm, &mut vma.frames, true)
    }
}

// LDPTE fills both halves of a pair. A previous access to a mapped
// sibling may have cached V=0 even for a page we never touched. Invalidate
// each installed pair before a syscall can dereference it under the VM lock.
#[cfg(target_arch = "loongarch64")]
#[inline]
fn invalidate_installed_pairs(start: VirtPageNum, count: usize) {
    if count == 0 { return; }
    unsafe { Instruction::invalidate_pairs(start.0, start.0 + count); }
}

// Holes in a linear mapping cannot start the fault-around path below.
// A dense run keeps the original multi-page fill, as does the tree.
#[inline]
fn isolated_touch(frames: &Resident, vpn: VirtPageNum) -> bool {
    let Resident::Linear { base, slots, .. } = frames else { return false };
    let end = vpn.0.wrapping_sub(*base);
    end < 3 || end > slots.len() || slots[end-3..end].iter().any(Option::is_none)
}

// After an initial write fault, try one page on each of the next three
// eligible allocations. A further real write fault of the same kind
// after exhausting the allowance raises it to seven, then fifteen.
// A prefill never earns new credit, even when the page is never used.
#[cfg(not(feature = "smp"))]
#[derive(Default)]
struct WriteBudget {
    left: u8,
    window: u8,
}

#[cfg(not(feature = "smp"))]
impl WriteBudget {
    #[inline]
    fn initial() -> Self { Self { left: 3, window: 0 } }

    #[inline]
    fn observe(&mut self) {
        let next = if self.left == 0 { (2 * self.window + 1).clamp(3, 15) } else { 3 };
        self.window = next;
        self.left = next;
    }

    // A miss leaves the newly admitted range lazy. Check every limit
    // before taking a page. Reuse the existing Vec capacity and use
    // empty slots for untouched pages between the old and new breaks.
    #[inline(always)]
    fn append_cached(&mut self, heap: &mut UserVmArea, table: &mut PageTable,
        old: VirtPageNum, end: VirtPageNum)
    {
        let Resident::Linear { base, slots, live } = &mut heap.frames else { return; };
        let len = slots.len();
        let step = end.0 - old.0;
        let new_len = len + step;
        if *live < 2 || *base + len != old.0 || !slots.last().is_some_and(Option::is_some)
            || new_len > slots.capacity() || new_len > super::resident::MAX_SLOTS
            || step > 1 && new_len - 1 > (*live + 1) * 16
        { return; }
        let tail = VirtPageNum(end.0 - 1);
        if !table.try_fill_private(tail, heap.map_perm, #[inline(always)] || {
            // Work in spare storage so even the sparse case cannot
            // call Vec growth or truncation after acquiring the page.
            let spare = slots.spare_capacity_mut().get_mut(..step)?;
            let (last, holes) = spare.split_last_mut()?;
            let (frame, clean) = crate::mm::allocator::take_cached_owner()?;
            if !clean { zero_anon_frame(&frame); }
            let ppn = frame.range_ppn.start;
            for hole in holes { hole.write(None); }
            last.write(Some(frame));
            // SAFETY: the checked spare slice covers exactly len..new_len.
            // Every slot there was initialized and no live slot was touched.
            unsafe { slots.set_len(new_len); }
            *live += 1;
            Some(ppn)
        }) { return; }
        #[cfg(target_arch = "loongarch64")]
        invalidate_installed_pairs(tail, 1);
        self.left -= 1;
    }

    // For a contiguous tail the next slot is the vector end. Avoid
    // creating, rediscovering and replacing a None slot. The page-table
    // helper checks the leaf before taking a physical page. Publication
    // is last, after the zeroed page belongs to the private VMA.
    #[inline]
    fn append(&mut self, heap: &mut UserVmArea, table: &mut PageTable, vpn: VirtPageNum) {
        let Resident::Linear { base, slots, live } = &mut heap.frames else { return; };
        if *base + slots.len() != vpn.0 || !slots.last().is_some_and(Option::is_some) { return; }
        if slots.len() == slots.capacity() {
            self.fill(heap, table, vpn);
            return;
        }
        if !crate::mm::allocator::heap_allocator::metadata_headroom()
            || !table.try_fill_private(vpn, heap.map_perm, #[inline(always)] || {
                let (frame, clean) = private_owner()?;
                if !clean { zero_anon_frame(&frame); }
                let ppn = frame.range_ppn.start;
                slots.push(Some(frame));
                *live += 1;
                Some(ppn)
            })
        {
            *self = Self::default();
            return;
        }
        #[cfg(target_arch = "loongarch64")]
        invalidate_installed_pairs(vpn, 1);
        self.left -= 1;
    }

    #[inline]
    fn fill(&mut self, area: &mut UserVmArea, table: &mut PageTable, page: VirtPageNum) -> bool {
        debug_assert_ne!(self.left, 0);
        if prefill_private(area, table, page) {
            self.left -= 1;
            true
        } else {
            // No further speculation under pressure or on an occupied PTE.
            *self = Self::default();
            false
        }
    }
}

// A bounded history of the offsets that actually faulted in similarly
// laid out private mappings. The first gap distinguishes different size
// classes even when their VMAs have the same length. Predictions never
// authorize access and never train themselves. Mixing layouts may waste
// a few zeroed pages, but can neither replace a PTE nor expose old data.
#[cfg(not(feature = "smp"))]
#[derive(Clone, Copy, Default)]
struct SparseWrites {
    tag: usize,
    pages: [u64; 4],
}

#[cfg(not(feature = "smp"))]
impl SparseWrites {
    #[inline(never)]
    fn observe(history: &mut Option<Box<[Self; 8]>>, area: &mut UserVmArea,
        table: &mut PageTable, page: VirtPageNum)
    {
        let Resident::Linear { base, slots, live } = &area.frames else { return };
        let start = area.range_va.start.floor().0;
        let size = area.range_va.end.ceil().0 - start;
        let pos = page.0 - start;
        if *base != start || *live < 2 || slots.len() != pos + 1
            || slots[0].is_none() || pos < 3 || pos >= size { return; }
        let Some(gap) = slots[1..slots.len().min(32)].iter().position(Option::is_some)
            .map(|i| i + 1).filter(|&n| n >= 3) else { return };
        if !crate::mm::allocator::heap_allocator::metadata_headroom() { return; }
        if history.is_none() {
            *history = Box::try_new([Self::default(); 8]).ok();
        }
        let Some(entries) = history.as_mut() else { return };
        let tag = (size << 5) | gap;
        let row = &mut entries[((size >> 5) ^ gap ^ (gap >> 2)) & 7];
        if row.tag != tag { *row = Self { tag, pages: [0; 4] }; }
        let mut word = pos >> 6;
        let here = 1u64 << (pos & 63);
        row.pages[word] |= here;
        // Only consider offsets strictly beyond the demand write, in
        // the current hardware leaf and this VMA. Check each vacant
        // software slot and PTE before publishing the new translation.
        let end = size.min(((page.0 | 511) + 1) - start);
        let mut bits = row.pages[word] & !(here | (here - 1));
        let mut next = || {
            while bits == 0 {
                word += 1;
                if word * 64 >= end { return None; }
                bits = row.pages[word];
            }
            let i = word * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            (i < end).then_some(VirtPageNum(start + i))
        };
        let Some(first) = next() else { return };
        // Only reserve pointer storage after a repeated layout has
        // predicted an actual successor. No frames, valid slots or PTEs
        // are added here. At most 256 pointers per matching mapping.
        if let Resident::Linear { slots, .. } = &mut area.frames {
            if slots.capacity() < size {
                let _ = slots.try_reserve_exact(size - slots.len());
            }
        }
        // Consume a larger batch only after the same leading gap and
        // multiple subsequent offsets have actually been observed. No
        // prediction spans a hardware leaf, a hole in the VMA or a guard.
        let mut plan = [first; 15];
        let mut len = 1;
        while len < plan.len() {
            let Some(at) = next() else { break; };
            plan[len] = at;
            len += 1;
        }
        install_sparse(area, table, &plan[..len]);
    }
}

// Fill only the selected addresses. A failed speculative insertion leaves
// any installed prefix intact. Unpublished owners drop after the leaf walk.
// The VMA and leaf bounds were checked when building the increasing plan.
#[cfg(not(feature = "smp"))]
#[inline(never)]
fn install_sparse(area: &mut UserVmArea, table: &mut PageTable, plan: &[VirtPageNum]) -> usize {
    debug_assert!((1..=15).contains(&plan.len()));
    let Resident::Linear { base, slots, live } = &mut area.frames else { return 0; };
    // Reserve the gaps once for increasing, in-capacity batches.
    // Restrict this to offsets already admissible at the original
    // density, so the optimization cannot pre-authorize a sparse jump.
    let old_len = slots.len();
    let last = plan[plan.len() - 1].0.wrapping_sub(*base);
    if plan.len() >= 2 && last >= old_len && last < slots.capacity()
        && last < super::resident::MAX_SLOTS
    {
        // Each successful insertion would admit the next gap. Prove
        // this for the whole increasing sequence before extending slots.
        // A short installation trims every uncommitted slot below.
        if last <= (*live + 1) * 16 || plan.iter().enumerate().all(|(i, page)| {
            page.0.wrapping_sub(*base) <= (*live + i + 1) * 16
        }) {
            slots.resize_with(last + 1, || None);
        }
    }
    let mut batch = [const { None }; 15];
    let prefix = if plan.len() >= 2 {
        crate::mm::allocator::take_owner_run(&mut batch[..plan.len()])
    } else { None };
    // The warm batch owns every frame and its whole index span is
    // already present. Keep capacity growth, single-frame allocations
    // and partial reserve fallback out of this leaf walk. An occupied
    // slot or PTE ends the run. Only installed owners are counted.
    if let Some(clean) = prefix.filter(|_| last < slots.len()) {
        let mut done = 0;
        table.try_fill_private_run(plan[0], area.map_perm, |vpn| {
            let slot = slots.get_mut(vpn.0.wrapping_sub(*base))?;
            if slot.is_some() { return None; }
            let frame = batch[done].take()?;
            if done >= clean { zero_anon_frame(&frame); }
            let ppn = frame.range_ppn.start;
            *slot = Some(frame);
            done += 1;
            Some((ppn, plan.get(done).copied()))
        }, |_page| {
            #[cfg(target_arch = "loongarch64")]
            invalidate_installed_pairs(_page, 1);
        });
        *live += done;
        if done < plan.len() && slots.len() != old_len {
            let keep = if done == 0 { old_len } else {
                old_len.max(plan[done - 1].0 - *base + 1)
            };
            slots.truncate(keep);
        }
        return done;
    }
    let mut done = 0;
    table.try_fill_private_run(plan[0], area.map_perm, |vpn| {
        let offset = vpn.0.wrapping_sub(*base);
        if offset >= super::resident::MAX_SLOTS { return None; }
        if offset >= slots.len() {
            if offset > (*live + 1) * 16 { return None; }
            if offset >= slots.capacity() && !Resident::grow_slots(slots, offset + 1) {
                return None;
            }
        } else if slots[offset].is_some() { return None; }
        let (frame, clean) = match prefix {
            Some(n) => (batch[done].take()?, done < n),
            None => private_owner()?,
        };
        if !clean { zero_anon_frame(&frame); }
        let ppn = frame.range_ppn.start;
        if offset >= slots.len() {
            slots.resize_with(offset, || None);
            slots.push(Some(frame));
        } else {
            slots[offset] = Some(frame);
        }
        *live += 1;
        done += 1;
        Some((ppn, plan.get(done).copied()))
    }, |_page| {
        #[cfg(target_arch = "loongarch64")]
        invalidate_installed_pairs(_page, 1);
    });
    if done != plan.len() {
        // Revert only vacant padding. Neither a failed slot nor any
        // later slot received an owner from this increasing plan.
        let keep = if done == 0 { old_len } else {
            old_len.max(plan[done - 1].0 - *base + 1)
        };
        slots.truncate(keep);
    }
    done
}

// Allocation headers often touch only separated pages in a growing
// heap. Learn short *transitions* between two strides, never the absolute
// location of a mapping. A repeated transition can cover up to 15 holes
// in advance. A new first-write fault is required to replenish the budget
// shared with brk's end-page fill. No frame or table pointer is cached.
#[cfg(not(feature = "smp"))]
#[derive(Default)]
struct HeapWrites {
    cursor: usize,
    stride: u8,
    budget: WriteBudget,
    next: [u8; 32],
}

#[cfg(not(feature = "smp"))]
impl HeapWrites {
    const CONFIDENT: u8 = 128;

    #[inline]
    fn observe(&mut self, page: usize) {
        let step = page.wrapping_sub(self.cursor);
        let old = self.stride;
        self.stride = if self.cursor != 0 && (2..32).contains(&step) { step as u8 } else { 0 };
        self.cursor = page;
        if old != 0 {
            let entry = &mut self.next[old as usize];
            // An unexpected fault (including a backwards touch) stops
            // this prediction until a stride transition repeats.
            *entry = if self.stride != 0 && (*entry & !Self::CONFIDENT) == self.stride {
                self.stride | Self::CONFIDENT
            } else { self.stride };
        }
    }

    // A stride alone need not force a full trap. The learned transition
    // must actually target an interior page below this new break.
    #[inline]
    fn next_in(&self, limit: usize) -> Option<(usize, u8)> {
        if self.stride == 0 || self.budget.left == 0 { return None; }
        let first = self.next[self.stride as usize];
        if first & Self::CONFIDENT == 0 { return None; }
        let step = first & !Self::CONFIDENT;
        let page = self.cursor + step as usize;
        (page + 1 < limit).then_some((page, step))
    }

    // The normal break-extension path fills the tail before trying an
    // interior stride. Only fill an existing hole here. A missed tail,
    // exhausted reserve, stale stride or occupied PTE is harmless: the
    // VMA has grown and a later real fault still owns the work.
    #[inline(never)]
    fn fill_cached_hole(&mut self, heap: &mut UserVmArea, table: &mut PageTable,
        page: usize, step: u8)
    {
        if self.budget.left == 0 || self.cursor < heap.range_va.start.floor().0
            || page + 1 >= heap.range_va.end.ceil().0 { return; }
        let Resident::Linear { base, slots, live } = &mut heap.frames else { return };
        let Some(slot) = slots.get_mut(page.wrapping_sub(*base)) else { return };
        if slot.is_some() { return; }
        let vpn = VirtPageNum(page);
        if !table.try_fill_private(vpn, heap.map_perm, #[inline(always)] || {
            let (frame, clean) = crate::mm::allocator::take_cached_owner()?;
            if !clean { zero_anon_frame(&frame); }
            let ppn = frame.range_ppn.start;
            *slot = Some(frame);
            *live += 1;
            Some(ppn)
        }) { return; }
        #[cfg(target_arch = "loongarch64")]
        invalidate_installed_pairs(vpn, 1);
        self.budget.left -= 1;
        self.cursor = page;
        self.stride = step;
    }

    fn predict(&mut self, heap: &mut UserVmArea, table: &mut PageTable, limit: usize) {
        if self.cursor < heap.range_va.start.floor().0 { return; }
        let Some((page, step)) = self.next_in(limit) else { return; };
        // A small extension commonly fits one header. Avoid building a
        // batch or walking to a different table leaf in that case.
        let following = self.next[step as usize];
        if self.budget.left == 1 || following & Self::CONFIDENT == 0
            || page + (following & !Self::CONFIDENT) as usize + 1 >= limit
        {
            if self.budget.fill(heap, table, VirtPageNum(page)) {
                self.cursor = page;
                self.stride = step;
            }
            return;
        }
        self.fill_strides(heap, table, page, limit);
    }

    // Keep predicted offsets local until the corresponding owners and
    // translations have actually been installed. A miss ends speculation.
    #[inline(never)]
    fn fill_strides(&mut self, heap: &mut UserVmArea, table: &mut PageTable,
        first: usize, limit: usize)
    {
        if !crate::mm::allocator::heap_allocator::metadata_headroom() {
            self.budget = WriteBudget::default();
            return;
        }
        let end = (limit - 1).min((first | 511) + 1);
        let mut plan = [VirtPageNum(first); 15];
        let mut len = 1;
        let mut last = self.cursor;
        while len < self.budget.left as usize {
            let page = plan[len - 1].0;
            let entry = self.next[page - last];
            let next = page + (entry & !Self::CONFIDENT) as usize;
            if entry & Self::CONFIDENT == 0 || next >= end { break; }
            plan[len] = VirtPageNum(next);
            last = page;
            len += 1;
        }
        let done = install_sparse(heap, table, &plan[..len]);
        if done != 0 {
            let prev = if done == 1 { self.cursor } else { plan[done - 2].0 };
            self.cursor = plan[done - 1].0;
            self.stride = (self.cursor - prev) as u8;
            self.budget.left -= done as u8;
        }
        if done != len { self.budget = WriteBudget::default(); }
    }
}

// Stack growth, sparse anonymous faults and writes to the shared zero
// page can reuse the same paired reserve as private first writes. Secure
// the owner before clearing or publishing a frame. Below the speculative
// watermark a demand fault still gets the normal reclaim-capable path.
#[inline]
fn demand_zero_owner() -> Option<StrongArc<FrameTracker>> {
    #[cfg(not(feature = "smp"))]
    if let Some((frame, clean)) = crate::mm::allocator::take_cached_owner() {
        if !clean { zero_anon_frame(&frame); }
        return Some(frame);
    }
    #[cfg(not(feature = "smp"))]
    let (frame, clean) = match crate::mm::allocator::try_private_frame() {
        Some(pair) => pair,
        None => (FrameAllocator.alloc_tracker(1)?, false),
    };
    #[cfg(feature = "smp")]
    let (frame, clean) = (FrameAllocator.alloc_tracker(1)?, false);
    let frame = crate::mm::allocator::try_page_owner(frame)?;
    if !clean { zero_anon_frame(&frame); }
    Some(frame)
}

// Only unpublished anonymous frames may reach this helper. Retain
// full-slice initialization for SMP, non-page sizes and scalar CPUs.
#[inline(always)]
fn zero_anon_frame(frame: &FrameTracker) {
    let bytes = frame.range_ppn.get_slice_mut::<u8>();
    #[cfg(not(feature = "smp"))]
    if let Ok(page) = <&mut [u8; 4096]>::try_from(&mut *bytes) {
        #[cfg(target_arch = "riscv64")]
        return crate::utils::zero_rv64::clear_page(page);
        #[cfg(target_arch = "loongarch64")]
        {
            let caps: usize;
            unsafe {
                core::arch::asm!("cpucfg {}, {}", out(reg) caps, in(reg) 2usize, options(nostack, nomem));
            }
            if caps & 0xc0 == 0xc0 {
                unsafe extern "C" {
                    fn alpha_bulk_la64(dst: *mut u8, src: *const u8, len: usize);
                }
                // Same one-page IRQ bound and vector state preservation
                // as bulk_la64. Null source selects the zeroing operation.
                unsafe { alpha_bulk_la64(page.as_mut_ptr(), core::ptr::null(), 4096); }
                return;
            }
        }
    }
    zero_anon_fallback(bytes);
}

// Keep the general zeroing loop out of each single-page provider.
#[cfg_attr(not(feature = "smp"), inline(never))]
fn zero_anon_fallback(bytes: &mut [u8]) {
    crate::utils::fast_zero(bytes);
}

// A speculative mmap/brk first page must not consume demand reserves
// or require an allocation to undo a failed attempt. Check the existing
// leaf first, reserve both owners before growing the resident index and
// publish the translation last. Actual faults use the normal paths below.
#[cfg(not(feature = "smp"))]
fn prefill_private(vma: &mut UserVmArea, table: &mut PageTable, vpn: VirtPageNum) -> bool {
    if !matches!(&vma.frames, Resident::Linear { .. }) { return false; }
    let installed = table.try_fill_private(vpn, vma.map_perm, || {
        // Recycled anonymous VMAs already have spare index space. Like
        // append_cached, use only an existing pair above the free-frame
        // watermark. Neither side allocates any kernel heap metadata.
        if let Resident::Linear { base, slots, live } = &mut vma.frames {
            if slots.is_empty() && slots.capacity() != 0 && *live == 0 {
                if let Some((frame, clean)) = crate::mm::allocator::take_cached_owner() {
                    if !clean { zero_anon_frame(&frame); }
                    let ppn = frame.range_ppn.start;
                    *base = vpn.0;
                    slots.push(Some(frame));
                    *live = 1;
                    return Some(ppn);
                }
            }
        }
        // Cold indices and ownership records can require heap growth.
        if !crate::mm::allocator::heap_allocator::metadata_headroom() { return None; }
        if !vma.frames.prepare(vpn, 1) { return None; }
        let Resident::Linear { base, slots, live } = &mut vma.frames else { return None; };
        let slot = &mut slots[vpn.0 - *base];
        if slot.is_some() { return None; }
        let (frame, clean) = private_owner()?;
        if !clean { zero_anon_frame(&frame); }
        let ppn = frame.range_ppn.start;
        *slot = Some(frame);
        *live += 1;
        Some(ppn)
    });
    #[cfg(target_arch = "loongarch64")]
    if installed { invalidate_installed_pairs(vpn, 1); }
    installed
}

// Obtain a page and its owner as a pair before using the separate
// allocation path. No stack entry is consumed on a cache miss.
#[inline(always)]
fn private_owner() -> Option<(StrongArc<FrameTracker>, bool)> {
    #[cfg(not(feature = "smp"))]
    if let Some(pair) = crate::mm::allocator::take_cached_owner() { return Some(pair); }
    private_owner_slow()
}

#[inline(never)]
fn private_owner_slow() -> Option<(StrongArc<FrameTracker>, bool)> {
    let (frame, clean) = crate::mm::allocator::try_private_frame()?;
    Some((crate::mm::allocator::try_page_owner(frame)?, clean))
}

// Do not publish a writable translation until a fully zeroed frame
// has an owning reference. Slow faults handle absent tables, scattered
// regions and memory pressure. There is no user page access here.
#[inline]
fn try_private_write(vma: &mut UserVmArea, table: &mut PageTable, vpn: VirtPageNum) -> bool {
    #[cfg(not(feature = "smp"))]
    if let Resident::Linear { base, slots, live } = &mut vma.frames {
        // Downward-growing private mappings (for example, thread stacks)
        // frequently touch just a few adjacent pages below the first one.
        // A fresh index starts with four slots. Grow at the same bounded
        // doublings as forward faults so the fifth page can stay linear.
        // Longer descents and gaps keep their ordinary fault handlers.
        if vpn.0 + 1 == *base && *live != 0 && slots.len() < 16 {
            let installed = table.try_fill_private(vpn, vma.map_perm, || {
                // The PTE is vacant. Reserve before obtaining an owner so
                // a failed allocation cannot change the base or live slots.
                let len = slots.len();
                if len == slots.capacity() && !Resident::grow_slots(slots, len + 1) {
                    return None;
                }
                let (frame, clean) = private_owner()?;
                if !clean { zero_anon_frame(&frame); }
                let ppn = frame.range_ppn.start;
                // The insertion now fits without reallocating. Moving
                // each original owner up one slot preserves its VPN.
                slots.insert(0, Some(frame));
                *base = vpn.0;
                *live += 1;
                Some(ppn)
            });
            #[cfg(target_arch = "loongarch64")]
            if installed { invalidate_installed_pairs(vpn, 1); }
            return installed;
        }
    }
    if !vma.frames.prepare(vpn, 1) { return false; }
    let Resident::Linear { base, slots, live } = &mut vma.frames else { return false; };
    let slot = &mut slots[vpn.0 - *base];
    if slot.is_some() { return false; }
    if !table.try_fill_private(vpn, vma.map_perm, || {
        let (frame, clean) = private_owner()?;
        if !clean { zero_anon_frame(&frame); }
        let ppn = frame.range_ppn.start;
        *slot = Some(frame);
        Some(ppn)
    }) { return false; }
    *live += 1;
    #[cfg(target_arch = "loongarch64")]
    invalidate_installed_pairs(vpn, 1);
    true
}

#[inline(never)]
fn fill_anonymous_run(table: &mut PageTable, vpn: VirtPageNum, perm: MapPerm, write: bool,
    slots: &mut [Option<StrongArc<FrameTracker>>]) -> usize
{
    // The caller checked existing holes before extending the array.
    // Newly appended slots are vacant by construction.
    let n = slots.len();
    debug_assert!((2..=32).contains(&n) && slots.iter().all(Option::is_none));
    if !write {
        let zero = &*ZERO_PAGE_ARC;
        let ppn = zero.range_ppn.start;
        return table.map_vacant_run(vpn, n, perm, false, |page| {
            slots[page.0 - vpn.0] = Some(zero.clone());
            Some(ppn)
        });
    }
    #[cfg(not(feature = "smp"))]
    if n >= 2 {
        // The VM owns the slots exclusively. Until publication they
        // contain only newly reserved frames, never old mappings.
        // Truncate on any PTE collision before reporting the live count.
        if let Some(clean) = crate::mm::allocator::take_owner_run(slots) {
            let installed = table.map_vacant_run(vpn, n, perm, true, |page| {
                let i = page.0 - vpn.0;
                let frame = slots[i].as_ref()?;
                if i >= clean { zero_anon_frame(frame); }
                Some(frame.range_ppn.start)
            });
            if installed != n {
                for uninstalled in &mut slots[installed..] { uninstalled.take(); }
            }
            return installed;
        }
    }
    let mut batch = [const { None }; 32];
    let initialized = crate::mm::allocator::reserve_fault_frames(&mut batch[..n]);
    // The warm path has already paired the frames and owners above.
    // On a cold pool avoid an IRQ guard and a failed lookup for every
    // page. No ownership is assumed from this hint. On allocation
    // failure retry the ordinary pool path with the original frame.
    #[cfg(not(feature = "smp"))]
    let cold = crate::mm::allocator::owner_pool_empty();
    table.map_vacant_run(vpn, n, perm, true, |page| {
        let i = page.0 - vpn.0;
        let frame = match batch[i].take() {
            Some(frame) => frame,
            None if i == 0 => FrameAllocator.alloc_tracker(1)?,
            None => return None,
        };
        #[cfg(not(feature = "smp"))]
        let frame = if cold {
            match hal::util::smart_point::VacantStrong::try_reserve() {
                Some(slot) => slot.initialize(frame),
                None => crate::mm::allocator::try_page_owner(frame)?,
            }
        } else {
            crate::mm::allocator::try_page_owner(frame)?
        };
        #[cfg(feature = "smp")]
        let frame = crate::mm::allocator::try_page_owner(frame)?;
        if i >= initialized { zero_anon_frame(&frame); }
        let ppn = frame.range_ppn.start;
        slots[i] = Some(frame);
        Some(ppn)
    })
}

// First touches stay lazy. A sequential run stops at a mapped page,
// a VMA boundary or a hardware leaf boundary.
fn map_anon_fault(
    vma: &mut UserVmArea,
    table: &mut PageTable,
    vpn: VirtPageNum,
    access: PageFaultAccessType,
) -> Result<(), ()> {
    // A sparse allocation often touches just its boundaries. Keep the
    // insertion position while looking back, avoiding a second tree
    // descent for the overwhelmingly common isolated page.
    const MAX_RUN: usize = 32;
    let available = (vma.range_va.end.ceil().0 - vpn.0).min(512 - (vpn.0 & 511));
    let population = vma.frames.len();
    // Plan against the original array. A sequential append used to grow
    // once for the fault itself, potentially again for its neighbours,
    // then scan the freshly initialized slots for collisions.
    let mut count = 1;
    if let Resident::Linear { base, slots, .. } = &vma.frames {
        if available > 1 && population >= 3 && !isolated_touch(&vma.frames, vpn) {
            // The preceding three slots exist, so offset <= slots.len().
            // A COW, zero-page or speculative owner ends the vacant run.
            let offset = vpn.0 - *base;
            let wanted = available.min(if population >= 8 { MAX_RUN } else { 8 });
            count = slots[offset..].iter().take(wanted)
                .position(Option::is_some).unwrap_or(wanted);
            if count == 0 { return Err(()); }
        }
    }
    // Never let a failed speculative reservation deny a single demand
    // page. A failed prepare leaves the existing owners untouched.
    if count > 1 && !vma.frames.prepare(vpn, count) { count = 1; }
    if count > 1 || vma.frames.prepare(vpn, 1) {
        let Resident::Linear { base, slots, live } = &mut vma.frames else { unreachable!() };
        let write = access.contains(PageFaultAccessType::WRITE);
        let mut perm = vma.map_perm;
        if !write { perm.remove(MapPerm::W); }
        let offset = vpn.0 - *base;
        let dest = &mut slots[offset..offset + count];
        let installed = if count == 1 {
            // No speculative array, frame reservation or cleanup for a
            // single touch. map_vacant_run checks the PTE before allocating.
            if dest[0].is_some() { return Err(()); }
            table.map_vacant_run(vpn, 1, perm, write, |_| {
                let frame = if write { demand_zero_owner()? } else { ZERO_PAGE_ARC.clone() };
                let ppn = frame.range_ppn.start;
                dest[0] = Some(frame);
                Some(ppn)
            })
        } else {
            fill_anonymous_run(table, vpn, perm, write, dest)
        };
        if installed == 0 { return Err(()); }
        *live += installed;
        #[cfg(target_arch = "loongarch64")]
        invalidate_installed_pairs(vpn, installed);
        return Ok(());
    }
    let mut cursor = vma.frames.tree().lower_bound_mut(core::ops::Bound::Included(&vpn));
    let sequential = if available > 1 && population >= 3 && !vma.map_flags.contains(MapFlags::SHARED) {
        let mut before = cursor.as_cursor();
        (1..=3).all(|distance| before.prev().is_some_and(|(&page, _)| page + distance == vpn))
    } else {
        false
    };
    let write = access.contains(PageFaultAccessType::WRITE);
    let mut perm = vma.map_perm;
    if !write { perm.remove(MapPerm::W); }
    if sequential {
        let count = available.min(if population >= 16 { MAX_RUN } else { 8 });
        let mut slots = [const { None }; MAX_RUN];
        let initialized = if write {
            crate::mm::allocator::reserve_fault_frames(&mut slots[..count])
        } else { 0 };
        let installed = table.map_vacant_run(vpn, count, perm, write, |page| {
            let frame = if write {
                let index = page.0 - vpn.0;
                let frame = slots[index].take()?;
                if index >= initialized { zero_anon_frame(&frame); }
                crate::mm::allocator::try_page_owner(frame)?
            } else {
                ZERO_PAGE_ARC.clone()
            };
            let ppn = frame.range_ppn.start;
            cursor.insert_before(page, frame).ok()?;
            Some(ppn)
        });
        if installed != 0 {
            #[cfg(target_arch = "loongarch64")]
            invalidate_installed_pairs(vpn, installed);
            return Ok(());
        }
    }
    // Publish only after securing the VPN in the frame map. Do not
    // overwrite an existing mapping even on a speculative heap fault.
    let frame = if write {
        demand_zero_owner().ok_or(())?
    } else {
        ZERO_PAGE_ARC.clone()
    };
    let ppn = frame.range_ppn.start;
    cursor.insert_before(vpn, frame).map_err(|_| ())?;
    if table.map_vacant_run(vpn, 1, perm, write, |_| Some(ppn)) == 0 {
        cursor.remove_prev();
        return Err(());
    }
    #[cfg(target_arch = "loongarch64")]
    invalidate_installed_pairs(vpn, 1);
    Ok(())
}

impl UserLazyFaultHandler for UserHeapHandler {
    fn handle_lazy_page_fault(
            vma: &mut UserVmArea,
            page_table: &mut PageTable,
            vpn: VirtPageNum,
            access_type: PageFaultAccessType,
        ) -> Result<(), ()> {
        map_anon_fault(vma, page_table, vpn, access_type)
    }
}

/// Reuse resident, full file pages without fetching data or resolving
/// private writes. The caller clips the window to this mapping's file data.
fn map_resident_neighbors(
    frames: &mut Resident, page_table: &mut PageTable, file: &Arc<dyn File>,
    vpn: VirtPageNum, offset: usize, end_vpn: usize, mut perm: MapPerm,
) {
    let Some(cache) = file.inode().ok().and_then(|inode| inode.cache()) else {
        return;
    };
    // Even writable private mappings must fault before modifying a cache page.
    perm.remove(MapPerm::W);
    let Some(start) = offset.checked_add(PAGE_SIZE) else { return };
    let end = cache.end().min(offset.saturating_add((end_vpn - vpn.0) * PAGE_SIZE));
    if start >= end {
        return;
    }
    let first = VirtPageNum(vpn.0 + 1);
    // The faulting page already established this leaf. Never start a new
    // page table under the cache lock: frame reclaim takes the same lock.
    let run = (end - start).div_ceil(PAGE_SIZE);
    debug_assert_eq!(vpn.0 >> 9, (first.0 + run - 1) >> 9);
    // Try the direct index before walking the ordered map. Limit the
    // fast path to an existing linear VMA. Stop at the first absent
    // page, nonempty destination slot or already populated PTE.
    #[cfg(not(feature = "smp"))]
    if matches!(frames, Resident::Linear { .. }) && run >= 4 {
        if let Some(n) = cache.with_indexed_run(start, run, |pages| {
            if !frames.prepare(first, run) { return 0; }
            let Resident::Linear { base, slots, live } = frames else { unreachable!() };
            let at = first.0 - *base;
            let mut pair = pages.iter().zip(&mut slots[at..at + run]);
            let n = page_table.map_vacant_run(first, run, perm, false, |_| {
                let (page, slot) = pair.next()?;
                let cached = page.as_ref()?;
                if slot.is_some() { return None; }
                let frame = cached.frame();
                let ppn = frame.range_ppn.start;
                *slot = Some(frame);
                Some(ppn)
            });
            *live += n;
            n
        }) {
            if n > 0 {
                #[cfg(target_arch = "loongarch64")]
                invalidate_installed_pairs(first, n);
                return;
            }
        }
    }
    let pages = cache.get_pages().rlock();
    // Avoid a speculative array allocation (or a conversion to the tree)
    // if the immediate successor isn't cached. Cold ELF faults often have
    // pages from a different part of the same executable in the cache.
    let mut range = pages.range(start..end);
    let Some(head) = range.next() else { return };
    if *head.0 != start { return; }
    let mut resident = core::iter::once(head).chain(range);
    // A dense page-cache window can reuse the same bounded resident
    // index as anonymous memory. No new I/O or permission promotion.
    let n = if frames.prepare(first, run) {
        let Resident::Linear { base, slots, live } = frames else { unreachable!() };
        let index = first.0 - *base;
        let mut dest = slots[index..index + run].iter_mut();
        let n = page_table.map_vacant_run(first, run, perm, false, |v| {
            let (&off, cached) = resident.next()?;
            let target = dest.next()?;
            if target.is_some() || off != offset + (v.0 - vpn.0) * PAGE_SIZE { return None; }
            let frame = cached.frame();
            let ppn = frame.range_ppn.start;
            *target = Some(frame);
            Some(ppn)
        });
        *live += n;
        n
    } else {
        let mut cursor = frames.tree().lower_bound_mut(core::ops::Bound::Excluded(&vpn));
        page_table.map_vacant_run(first, run, perm, false, |at| {
            let (&off, page) = resident.next()?;
            if off != offset + (at.0 - vpn.0) * PAGE_SIZE { return None; }
            cursor.insert_before(at, page.frame()).ok()?;
            Some(page.ppn())
        })
    };
    #[cfg(target_arch = "loongarch64")]
    invalidate_installed_pairs(first, n);
    #[cfg(not(target_arch = "loongarch64"))]
    let _ = n;
}

impl UserLazyFaultHandler for UserMmapHandler {
    fn handle_lazy_page_fault(
        vma: &mut UserVmArea,
        page_table: &mut PageTable,
        vpn: VirtPageNum,
        access_type: PageFaultAccessType,
    ) -> Result<(), ()> {
        if let UserVmFile::File(file) = &vma.file {
            // file mapping
            let base_vpn = vma.range_va.start.floor().0;
            let offset = vma.offset.checked_add((vpn.0 - base_vpn) * PAGE_SIZE).ok_or(())?;
            assert_eq!(offset % Constant::PAGE_SIZE, 0);
            let shared = vma.map_flags.contains(MapFlags::SHARED);
            // A scan that consumed the previous window can map a larger
            // contiguous cache prefix. Read-only data can start with 128 pages.
            // Other mappings start with at most 64 pages. Stop at this leaf, even if the VMA spans multiple leaves.
            let window = if vma.frames.len() >= 64 && vma.frames.ends_at(vpn) { 256 }
                else if !vma.map_perm.intersects(MapPerm::W | MapPerm::X) { 128 }
                else { 64 };
            let end_vpn = vma.range_va.end.ceil().0.min(vpn.0 + window.min(512 - (vpn.0 & 511)));
            if shared {
                PageFaultProcessor::map_shared_file(
                    page_table, vpn, access_type, file, offset, vma.map_perm, &mut vma.frames,
                )?;
            } else {
                PageFaultProcessor::map_private_file(
                    page_table, vpn, access_type, file, offset, PAGE_SIZE,
                    vma.map_perm, &mut vma.frames,
                )?;
            }
            // Speculation must not perform backend I/O, dirty neighboring
            // pages or break COW. Map only the contiguous resident prefix.
            if access_type.contains(PageFaultAccessType::WRITE)
                || (shared && vma.map_perm.contains(MapPerm::W))
                || vpn.0 + 1 >= end_vpn
            {
                return Ok(());
            }
            map_resident_neighbors(&mut vma.frames, page_table, file, vpn, offset, end_vpn, vma.map_perm);
            Ok(())
        } else if let UserVmFile::Shm(shm) = &vma.file {
            // shm mapping
            let offset = vma.offset + (vpn.0 - vma.range_va.start.floor().0) * Constant::PAGE_SIZE;
            assert_eq!(offset % Constant::PAGE_SIZE, 0);
            PageFaultProcessor::map_shared_memory(
                page_table, 
                vpn, 
                access_type, 
                shm.clone(), 
                offset,
                vma.map_perm,
                &mut vma.frames
            )
        } else {
            map_anon_fault(vma, page_table, vpn, access_type)
        }
    }
}


/// lock pages avoid swapping out
pub struct UserVmPagesLocker {
    // todo...
}

impl Clone for UserVmPagesLocker {
    fn clone(&self) -> Self {
        Self {  }
    }
}

impl Drop for UserVmPagesLocker {
    fn drop(&mut self) {
        // to unlock pages
    }
}

unsafe impl Send for UserVmPagesLocker {}
