// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
use crate::allocator::FrameAllocatorHal;
use crate::addr::{PhysPageNum, VirtPageNum, PhysAddr, VirtAddr};

use bitflags::bitflags;

bitflags! {
    pub struct MapPerm: u8 {
        /// Readable
        const R = 1 << 0;
        /// Writable
        const W = 1 << 1;
        /// Executable
        const X = 1 << 2;
        /// User-mode accessible
        const U = 1 << 3;
    }
}

pub trait PageTableEntryHal {
    fn new(ppn: PhysPageNum, map_flags: MapPerm) -> Self;

    fn flags(&self) -> MapPerm;

    fn set_flags(&mut self, map_flags: MapPerm) -> &mut Self;

    fn ppn(&self) -> PhysPageNum;

    fn set_ppn(&mut self, ppn: PhysPageNum) -> &mut Self ;

    fn is_valid(&self) -> bool;
    
    fn set_valid(&mut self, val: bool) -> &mut Self ;

    fn is_user(&self) -> bool {
        self.flags().contains(MapPerm::U)
    }

    fn set_user(&mut self, val: bool) -> &mut Self {
        if val {
            self.set_flags(self.flags() | MapPerm::U);
        } else {
            self.set_flags(self.flags() & !MapPerm::U);
        }
        self
    }

    fn is_readable(&self) -> bool {
        self.flags().contains(MapPerm::R)
    }

    fn set_readable(&mut self, val: bool) -> &mut Self {
        if val {
            self.set_flags(self.flags() | MapPerm::R);
        } else {
            self.set_flags(self.flags() & !MapPerm::R);
        }
        self
    }

    fn is_writable(&self) -> bool {
        self.flags().contains(MapPerm::W)
    }

    fn set_writable(&mut self, val: bool) -> &mut Self {
        if val {
            self.set_flags(self.flags() | MapPerm::W);
        } else {
            self.set_flags(self.flags() & !MapPerm::W);
        }
        self
    }

    fn is_executable(&self) -> bool {
        self.flags().contains(MapPerm::X)
    }

    fn set_executable(&mut self, val: bool) -> &mut Self {
        if val {
            self.set_flags(self.flags() | MapPerm::X);
        } else {
            self.set_flags(self.flags() & !MapPerm::X);
        }
        self
    }

    fn is_cow(&self) -> bool;

    fn set_cow(&mut self, val: bool) -> &mut Self;

    fn is_dirty(&self) -> bool;

    fn set_dirty(&mut self, val: bool) -> &mut Self;

    fn is_access(&self) -> bool;

    fn set_access(&mut self, val: bool) -> &mut Self;
    
    fn is_leaf(&self) -> bool;
}

pub trait PageTableHal<PTE: PageTableEntryHal, A: FrameAllocatorHal> {
    fn from_token(token: usize, alloc: A) -> Self;
    fn get_token(&self) -> usize;
    fn translate_va(&self, va: VirtAddr) -> Option<PhysAddr>;
    fn translate_vpn(&self, vpn: VirtPageNum) -> Option<PhysPageNum>;
    fn new_in(asid: usize, alloc: A) -> Self;
    fn find_pte(&self, vpn: VirtPageNum) -> Option<(&mut PTE, usize)>;
    /// Batched range validation walking upper page-table levels once per 2 MiB chunk.
    /// Returns the first VPN in `start..end` that lacks the required user access permissions.
    fn first_fault_vpn(&self, start: VirtPageNum, end: VirtPageNum, write: bool) -> Option<VirtPageNum> {
        let mut vpn = start;
        while vpn < end {
            if let Some((pte, _)) = self.find_pte(vpn) {
                let flags = pte.flags();
                let ok = pte.is_valid()
                    && flags.contains(MapPerm::U)
                    && pte.is_access()
                    && if write { flags.contains(MapPerm::W) && pte.is_dirty() } else { flags.contains(MapPerm::R) };
                if ok {
                    vpn = VirtPageNum(vpn.0 + 1);
                    continue;
                }
            }
            return Some(vpn);
        }
        None
    }
    fn map(&mut self, vpn: VirtPageNum, ppn: PhysPageNum, perm: MapPerm, level: PageLevel) -> Result<&mut PTE, ()>;
    fn unmap(&mut self, vpn: VirtPageNum) -> Result<PTE, ()>;
    fn clear(&mut self);
    unsafe fn enable_high(&self);
    unsafe fn enable_low(&self);
    unsafe fn enable_low_raw(token: usize, asid: usize);
    fn enabled(&self) -> bool;
}

#[cfg(target_arch = "riscv64")]
mod riscv64;

#[cfg(target_arch = "riscv64")]
#[allow(unused)]
pub use riscv64::*;

#[cfg(target_arch = "loongarch64")]
mod loongarch64;

#[cfg(target_arch = "loongarch64")]
#[allow(unused)]
pub use loongarch64::*;

impl<A: FrameAllocatorHal + Clone> PageTable<A> {
    /// Install newly backed pages in a single base-page leaf. Never replace
    /// an existing translation, even if the caller supplies more backing.
    pub fn map_vacant_run(
        &mut self, start: VirtPageNum, count: usize, perm: MapPerm, dirty: bool,
        mut provide: impl FnMut(VirtPageNum) -> Option<PhysPageNum>,
    ) -> usize {
        let table = self.table_create(start, PageLevel::Small);
        // All slots in this run have identical access, cache and dirty
        // attributes. Only the page number changes for each provider hit.
        let mut template = PageTableEntry::mapped(PhysPageNum(0), perm);
        if dirty { template.set_dirty(true); }
        let mut installed = 0;
        for entry in table[start.0 & 511..].iter_mut().take(count) {
            if entry.is_valid() {
                break;
            }
            let Some(ppn) = provide(VirtPageNum(start.0 + installed)) else { break };
            let mut mapped = template;
            mapped.set_ppn(ppn);
            *entry = mapped;
            installed += 1;
        }
        installed
    }

    /// Populate a new user address space. Only resident VPNs are supplied,
    /// so sparse holes remain unmapped even within a shared leaf table.
    pub fn map_small_pages(
        &mut self,
        pages: impl Iterator<Item = (VirtPageNum, PhysPageNum, bool)>,
        perm: MapPerm,
    ) {
        let mut pages = pages.peekable();
        while let Some(&(vpn, _, _)) = pages.peek() {
            let table = self.table_create(vpn, PageLevel::Small);
            while let Some((page, frame, cow)) = pages.next_if(|p| p.0.0 >> 9 == vpn.0 >> 9) {
                let mut entry = PageTableEntry::mapped(frame, perm);
                if cow {
                    entry.set_writable(false).set_dirty(false);
                }
                table[page.0 & 511] = entry;
            }
        }
    }

    /// Populate disjoint slots of a freshly cloned user VMA. Both
    /// architectures can reuse the same permission template in a VMA,
    /// including their own initial access and dirty semantics. Keep a
    /// parent's private pages write-protected in the child, even when
    /// the stored VMA permissions allow a later copy-on-write fault.
    pub fn map_fork_slots<T>(
        &mut self, first: VirtPageNum, slots: &[Option<T>], perm: MapPerm,
        private: bool, frame_number: impl Fn(&T) -> PhysPageNum,
    ) {
        let mut template = PageTableEntry::mapped(PhysPageNum(0), perm);
        if private {
            template.set_writable(false).set_dirty(false);
        }
        let mut offset = 0;
        while offset < slots.len() {
            let vpn = VirtPageNum(first.0 + offset);
            let lo = vpn.0 & 511;
            let n = (512 - lo).min(slots.len() - offset);
            let source = &slots[offset..offset + n];
            offset += n;
            let Some(start) = source.iter().position(Option::is_some) else { continue };
            let table = self.table_create(vpn, PageLevel::Small);
            for (frame, dest) in source[start..].iter().zip(&mut table[lo + start..lo + n]) {
                if let Some(frame) = frame {
                    let mut pte = template;
                    pte.set_ppn(frame_number(frame));
                    *dest = pte;
                }
            }
        }
    }

    // Borrow one base-page table without creating parents. No leaf
    // reference survives the exclusive borrow of the address space.
    #[inline(always)]
    fn private_leaf(&mut self, vpn: VirtPageNum) -> Option<&mut [PageTableEntry; 512]> {
        use crate::addr::{PhysAddrHal, PhysPageNumHal, VirtPageNumHal};
        use crate::constant::{Constant, ConstantsHal};

        let mut ppn = self.root_ppn;
        for &index in &vpn.indexes()[..Constant::PG_LEVEL - 1] {
            let parent = &ppn.start_addr().get_ref::<[PageTableEntry; 512]>()[index];
            #[cfg(target_arch = "riscv64")]
            if !parent.is_valid() || parent.is_leaf() { return None; }
            #[cfg(target_arch = "loongarch64")]
            if parent.bits == 0 { return None; }
            ppn = parent.ppn();
        }
        Some(ppn.start_addr().get_mut::<[PageTableEntry; 512]>())
    }

    /// Install one private page in an existing base-page table. A
    /// missing parent, huge mapping, present PTE or failed reservation
    /// leaves the original translation untouched. No speculative tables.
    #[inline(always)]
    pub fn try_fill_private(
        &mut self, vpn: VirtPageNum, perm: MapPerm,
        provide: impl FnOnce() -> Option<PhysPageNum>,
    ) -> bool {
        let Some(leaf) = self.private_leaf(vpn) else { return false };
        let entry = &mut leaf[vpn.0 & 511];
        if entry.bits != 0 { return false; }
        let Some(frame) = provide() else { return false; };
        let mut mapped = PageTableEntry::mapped(frame, perm);
        mapped.set_dirty(true);
        *entry = mapped;
        true
    }

    /// Install an increasing sequence within one existing leaf. The
    /// provider commits an owner for a vacant PTE and optionally requests
    /// another page. On failure the successful prefix remains installed.
    #[inline]
    pub fn try_fill_private_run(
        &mut self, mut page: VirtPageNum, perm: MapPerm,
        mut provide: impl FnMut(VirtPageNum) -> Option<(PhysPageNum, Option<VirtPageNum>)>,
        mut installed: impl FnMut(VirtPageNum),
    ) -> bool {
        let Some(leaf) = self.private_leaf(page) else { return false };
        let mut template = PageTableEntry::mapped(PhysPageNum(0), perm);
        template.set_dirty(true);
        loop {
            let dst = &mut leaf[page.0 & 511];
            if dst.bits != 0 { return false; }
            let Some((ppn, next)) = provide(page) else { return false };
            template.set_ppn(ppn);
            *dst = template;
            installed(page);
            let Some(next) = next else { return true };
            if next.0 <= page.0 || next.0 >> 9 != page.0 >> 9 { return false; }
            page = next;
        }
    }

    /// Borrow the remainder of a single base-page table without
    /// creating intermediate levels. Missing or huge mappings fall back.
    /// The caller keeps the address space locked and checks each leaf.
    #[inline]
    pub fn small_entries_from(&self, vpn: VirtPageNum) -> Option<&[PageTableEntry]> {
        use crate::addr::{PhysAddrHal, PhysPageNumHal, VirtPageNumHal};
        use crate::constant::{Constant, ConstantsHal};

        let mut ppn = self.root_ppn;
        for &index in &vpn.indexes()[..Constant::PG_LEVEL - 1] {
            let parent = &ppn.start_addr().get_ref::<[PageTableEntry; 512]>()[index];
            #[cfg(target_arch = "riscv64")]
            if !parent.is_valid() || parent.is_leaf() { return None; }
            #[cfg(target_arch = "loongarch64")]
            if parent.bits == 0 { return None; }
            ppn = parent.ppn();
        }
        let entries = ppn.start_addr().get_ref::<[PageTableEntry; 512]>();
        Some(&entries[vpn.0 & 511..])
    }

    /// Process a linear resident array without constructing a VPN and
    /// checking its upper levels at every occupied slot. Whole leaf holes
    /// have no page table at all. Never change a sibling VMA or a hole.
    pub fn visit_resident_slots<T>(
        &mut self, first: VirtPageNum, slots: &[Option<T>],
        mut apply: impl FnMut(&mut PageTableEntry),
    ) {
        let mut offset = 0;
        while offset < slots.len() {
            let vpn = VirtPageNum(first.0 + offset);
            let lo = vpn.0 & 511;
            let n = (512 - lo).min(slots.len() - offset);
            let source = &slots[offset..offset + n];
            offset += n;
            let Some(start) = source.iter().position(Option::is_some) else { continue };
            use crate::addr::{PhysAddrHal, PhysPageNumHal, VirtPageNumHal};
            use crate::constant::{Constant, ConstantsHal};
            let mut ppn = self.root_ppn;
            for &index in &vpn.indexes()[..Constant::PG_LEVEL - 1] {
                let parent = &ppn.start_addr().get_ref::<[PageTableEntry; 512]>()[index];
                #[cfg(target_arch = "riscv64")]
                assert!(parent.is_valid() && !parent.is_leaf());
                #[cfg(target_arch = "loongarch64")]
                assert_ne!(parent.bits, 0);
                ppn = parent.ppn();
            }
            let table = ppn.start_addr().get_mut::<[PageTableEntry; 512]>();
            for (slot, pte) in source[start..].iter().zip(&mut table[lo + start..lo + n]) {
                if slot.is_some() { apply(pte); }
            }
        }
    }

    /// Visit resident base pages of a locked user VMA. A sparse, ordered
    /// run needs just one upper-level walk per 2 MiB. Do not visit holes or
    /// descend through a huge leaf. No table pointer survives the call.
    pub fn visit_small_pages(
        &mut self,
        pages: impl Iterator<Item = VirtPageNum>,
        mut apply: impl FnMut(&mut PageTableEntry),
    ) {
        use crate::addr::{PhysAddrHal, PhysPageNumHal, VirtPageNumHal};
        use crate::constant::{Constant, ConstantsHal};

        let mut pages = pages.peekable();
        while let Some(&vpn) = pages.peek() {
            let mut ppn = self.root_ppn;
            for &index in &vpn.indexes()[..Constant::PG_LEVEL - 1] {
                let parent = &ppn.start_addr().get_ref::<[PageTableEntry; 512]>()[index];
                #[cfg(target_arch = "riscv64")]
                assert!(parent.is_valid() && !parent.is_leaf());
                #[cfg(target_arch = "loongarch64")]
                assert_ne!(parent.bits, 0);
                ppn = parent.ppn();
            }
            let leaf = ppn.start_addr().get_mut::<[PageTableEntry; 512]>();
            while let Some(next) = pages.next_if(|v| v.0 >> 9 == vpn.0 >> 9) {
                apply(&mut leaf[next.0 & 511]);
            }
        }
    }
}
