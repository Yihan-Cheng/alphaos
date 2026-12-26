use core::{arch::asm, fmt::Debug};

use log::{info, warn};
use loongArch64::register::{self, estat::{Exception, Interrupt, Trap}};

use crate::{addr::{VirtAddr, VirtAddrHal, VirtPageNum}, allocator::FakeFrameAllocator, board::MAX_PROCESSORS, constant::{Constant, ConstantsHal}, instruction::{Instruction, InstructionHal}, pagetable::{MapPerm, PTEFlags, PageTable, PageTableEntryHal, PageTableHal}, println};

use super::{FloatContextHal, TrapContextHal, TrapType, TrapTypeHal};

core::arch::global_asm!(include_str!("trap.S"),
    recipe = const core::mem::offset_of!(TrapContext, repeat),
    discard = const super::Repeat::DISCARD,
    zero_fill = const super::Repeat::ZERO,
    attr = const super::Repeat::ATTR,
    action = const super::Repeat::ACTION,
    direct = const super::Repeat::DIRECT_ATTR,
    extended = const super::Repeat::EXTENDED_ATTR,
    ready_set = const super::Repeat::READY_SET,
    file_io = const super::Repeat::FILE_IO,
    tmp_open = const super::Repeat::TMP_OPEN,
    tmp_fd = const core::mem::offset_of!(super::Repeat, data) + 12 * size_of::<usize>(),
);

// True after this time slice's first FP trap, until switch-out or exec.
pub(crate) static mut FP_ACTIVE: [bool; MAX_PROCESSORS] = [false; MAX_PROCESSORS];

impl TrapTypeHal for TrapType {
    #[inline(always)]
    fn get() -> Self {
        // The user vector still has interrupts masked. Only exceptional
        // exits need the complete cause decoder and fault address.
        if register::estat::read().ecode() == 0xb { Self::Syscall } else { get_trap_type() }
    }
    
    fn get_debug() -> (Self, usize) {
        (get_trap_type(), loongArch64::register::era::read().raw())
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct TrapContext {
    /// user-to-kernel should save:
    /// general regs[0..31]
    pub(crate) r: [usize; 32], // 0 ~ 31
    /// CSR PRMD
    pub(crate) prmd: register::prmd::Prmd, // 32
    /// CSR era (sepc)
    pub(crate) era: usize, // 33

    /// kernel-to-user should save:
    pub(crate) kernel_ctx: KernelContext, // 34 ~ 46

    /// float registers
    pub(crate) user_fx: FloatContext, // 47 ~ 79
    /// used in multi_core
    pub repeat: super::Repeat,
    pub(crate) stored: usize, // 80
    // /// used for signal, when using SA_RESTART flag, need to restore last user arg0
    // pub(crate) last_user_arg0: usize, // 81
}

impl Debug for TrapContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TrapContext").field("r", &self.r).field("era", &self.era).field("kernel_ctx", &self.kernel_ctx).field("user_fx", &self.user_fx).field("stored", &self.stored).finish()
    }
}

#[allow(unused)]
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct KernelContext {
    /// stack point
    pub(crate) sp: usize, // 0
    /// return address
    pub(crate) ra: usize, // 1
    /// static registers
    pub(crate) s: [usize; 9], // 2 ~ 10
    /// frame pointer
    pub(crate) fp: usize, // 11
    /// thread pointer
    pub(crate) tp: usize, // 12
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct FloatContext {
    pub(crate) f: [f64; 32], // 0 ~ 31
    pub(crate) fcsr: u32, // 32
    pub(crate) need_save: u8, // 32
    pub(crate) need_restore: u8, // 32
    pub(crate) signal_dirty: u8, // 32
    pub(crate) fcc: u64, // 33, one condition flag per byte
}

impl TrapContext {
    /// Complete integer state at a full exception boundary.
    pub fn integer_state(&mut self) -> &mut [usize; 32] { &mut self.r }
}

impl TrapContextHal for TrapContext {
    #[inline]
    fn syscall_id(&self) -> usize {
        self.r[11]
    }

    #[inline]
    fn syscall_arg_nth(&self, n: usize) -> usize {
        assert!(n < 6);
        self.r[4 + n]
    }

    fn arg_nth(&self, n: usize) -> usize {
        if n < 8 {
            self.r[4 + n]
        } else {
            panic!("unsupported arguments number")
        }
    }

    fn set_arg_nth(&mut self, n: usize, arg: usize) {
        if n < 8 {
            self.r[4 + n] = arg
        } else {
            panic!("unsupported arguments number")
        }
    }

    #[inline]
    fn ret_nth(&self, n: usize) -> usize {
        if n < 2 {
            self.r[4 + n]
        } else {
            panic!("unsupported return number")
        }
    }

    #[inline]
    fn set_ret_nth(&mut self, n: usize, ret: usize) {
        if n < 2 {
            self.r[4 + n] = ret;
        } else {
            panic!("unsupported return number")
        }
    }

    fn ra(&mut self) -> &mut usize {
        &mut self.r[1]
    }

    fn sp(&mut self) -> &mut usize {
        &mut self.r[3]
    }

    fn tp(&mut self) -> &mut usize {
        &mut self.r[2]
    }

    #[inline]
    fn sepc(&mut self) -> &mut usize {
        &mut self.era
    }

    fn app_init_context(entry: usize, sp: usize, argc: usize, argv: usize, envp: usize) -> Self {
        // set CPU privilege to User with interrupts enabled after trapping back
        unsafe {
            register::prmd::set_pplv(register::CpuMode::Ring3);
            register::prmd::set_pie(true);
            Instruction::disable_interrupt();
            FP_ACTIVE[register::cpuid::read().core_id()] = false;
        }
        let mut cs = Self {
            r: [0usize; 32],
            prmd: register::prmd::read(),
            era: entry,
            kernel_ctx: KernelContext::new(),
            user_fx: FloatContext::new(),
            repeat: super::Repeat::EMPTY,
            stored: 0
        };
        *cs.sp() = sp;
        cs.set_arg_nth(0, argc);
        cs.set_arg_nth(1, argv);
        cs.set_arg_nth(2, envp);
        cs
    }

    fn save_to(&mut self, idx: usize, v: usize) {
        assert!(idx == 0);
        self.stored = v;
    }

    fn load_from(&mut self, idx: usize) -> usize {
        assert!(idx == 0);
        self.stored
    }

    #[inline]
    fn mark_fx_save(&mut self) {
        let enabled = register::euen::read().fpe() as u8;
        self.user_fx.need_save |= enabled;
        self.user_fx.signal_dirty |= enabled;
    }

    #[inline]
    fn fx_yield_task(&mut self) {
        self.user_fx.yield_task();
    }

    fn fx_encounter_signal(&mut self) {
        self.user_fx.encounter_signal();
    }

    #[inline]
    fn fx_restore(&mut self) {
        self.user_fx.restore();
    }

    // fn save_last_user_arg0(&mut self) {
    //     self.last_user_arg0 = self.r[4];
    // }

    // fn restore_last_user_arg0(&mut self) {
    //     self.r[4] = self.last_user_arg0;
    // }
}

impl FloatContext {
    // Safety: FP enabled, current task owns the registers, and base
    // addresses the complete aligned kernel or pinned user FP image.
    // The signal ABI puts FCC before FCSR. FloatContext reverses them.
    #[inline(always)]
    pub(crate) unsafe fn spill_fp<const SIGNAL: bool>(base: *mut u8) {
        unsafe {
            let mut _t: usize = 1; // as long as not x0
            core::arch::asm!("
                fst.d  $f0, {0},  0*8
                fst.d  $f1, {0},  1*8
                fst.d  $f2, {0},  2*8
                fst.d  $f3, {0},  3*8
                fst.d  $f4, {0},  4*8
                fst.d  $f5, {0},  5*8
                fst.d  $f6, {0},  6*8
                fst.d  $f7, {0},  7*8
                fst.d  $f8, {0},  8*8
                fst.d  $f9, {0},  9*8
                fst.d $f10, {0}, 10*8
                fst.d $f11, {0}, 11*8
                fst.d $f12, {0}, 12*8
                fst.d $f13, {0}, 13*8
                fst.d $f14, {0}, 14*8
                fst.d $f15, {0}, 15*8
                fst.d $f16, {0}, 16*8
                fst.d $f17, {0}, 17*8
                fst.d $f18, {0}, 18*8
                fst.d $f19, {0}, 19*8
                fst.d $f20, {0}, 20*8
                fst.d $f21, {0}, 21*8
                fst.d $f22, {0}, 22*8
                fst.d $f23, {0}, 23*8
                fst.d $f24, {0}, 24*8
                fst.d $f25, {0}, 25*8
                fst.d $f26, {0}, 26*8
                fst.d $f27, {0}, 27*8
                fst.d $f28, {0}, 28*8
                fst.d $f29, {0}, 29*8
                fst.d $f30, {0}, 30*8
                fst.d $f31, {0}, 31*8
                movfcsr2gr {1}, $fcsr0
                st.w  {1}, {0}, {csr}
                movcf2gr {1}, $fcc0
                st.b {1}, {0}, {fcc}+0
                movcf2gr {1}, $fcc1
                st.b {1}, {0}, {fcc}+1
                movcf2gr {1}, $fcc2
                st.b {1}, {0}, {fcc}+2
                movcf2gr {1}, $fcc3
                st.b {1}, {0}, {fcc}+3
                movcf2gr {1}, $fcc4
                st.b {1}, {0}, {fcc}+4
                movcf2gr {1}, $fcc5
                st.b {1}, {0}, {fcc}+5
                movcf2gr {1}, $fcc6
                st.b {1}, {0}, {fcc}+6
                movcf2gr {1}, $fcc7
                st.b {1}, {0}, {fcc}+7
            ",
            in(reg) base,
            inout(reg) _t,
            csr = const if SIGNAL { 33*8 } else { 32*8 },
            fcc = const if SIGNAL { 32*8 } else { 33*8 },
            );
        }
    }

    // Safety: FP enabled, current task owns the registers, and base
    // addresses the complete aligned kernel or pinned user FP image.
    // The signal ABI puts FCC before FCSR. FloatContext reverses them.
    #[inline(always)]
    pub(crate) unsafe fn reload_fp<const SIGNAL: bool>(base: *const u8) {
        unsafe {
            let mut _t: usize = 1; // as long as not x0
            core::arch::asm!("
                fld.d  $f0, {0},  0*8
                fld.d  $f1, {0},  1*8
                fld.d  $f2, {0},  2*8
                fld.d  $f3, {0},  3*8
                fld.d  $f4, {0},  4*8
                fld.d  $f5, {0},  5*8
                fld.d  $f6, {0},  6*8
                fld.d  $f7, {0},  7*8
                fld.d  $f8, {0},  8*8
                fld.d  $f9, {0},  9*8
                fld.d $f10, {0}, 10*8
                fld.d $f11, {0}, 11*8
                fld.d $f12, {0}, 12*8
                fld.d $f13, {0}, 13*8
                fld.d $f14, {0}, 14*8
                fld.d $f15, {0}, 15*8
                fld.d $f16, {0}, 16*8
                fld.d $f17, {0}, 17*8
                fld.d $f18, {0}, 18*8
                fld.d $f19, {0}, 19*8
                fld.d $f20, {0}, 20*8
                fld.d $f21, {0}, 21*8
                fld.d $f22, {0}, 22*8
                fld.d $f23, {0}, 23*8
                fld.d $f24, {0}, 24*8
                fld.d $f25, {0}, 25*8
                fld.d $f26, {0}, 26*8
                fld.d $f27, {0}, 27*8
                fld.d $f28, {0}, 28*8
                fld.d $f29, {0}, 29*8
                fld.d $f30, {0}, 30*8
                fld.d $f31, {0}, 31*8
                ld.w  {1}, {0}, {csr}
                movgr2fcsr $fcsr0, {1}
                ld.bu {1}, {0}, {fcc}+0
                movgr2cf $fcc0, {1}
                ld.bu {1}, {0}, {fcc}+1
                movgr2cf $fcc1, {1}
                ld.bu {1}, {0}, {fcc}+2
                movgr2cf $fcc2, {1}
                ld.bu {1}, {0}, {fcc}+3
                movgr2cf $fcc3, {1}
                ld.bu {1}, {0}, {fcc}+4
                movgr2cf $fcc4, {1}
                ld.bu {1}, {0}, {fcc}+5
                movgr2cf $fcc5, {1}
                ld.bu {1}, {0}, {fcc}+6
                movgr2cf $fcc6, {1}
                ld.bu {1}, {0}, {fcc}+7
                movgr2cf $fcc7, {1}
            ",
            in(reg) base,
            inout(reg) _t,
            csr = const if SIGNAL { 33*8 } else { 32*8 },
            fcc = const if SIGNAL { 32*8 } else { 33*8 },
            );
        }
    }
}

impl FloatContextHal for FloatContext {
    fn new() -> Self {
        // First FP use must not see registers left by a previous task.
        Self { need_restore: 1, ..unsafe { core::mem::zeroed() } }
    }

    fn save(&mut self) {
        if self.need_save == 0 {
            return;
        }
        self.need_save = 0;
        //warn!("FP save");
        let last_fpe = register::euen::read().fpe();
        register::euen::set_fpe(true);
        unsafe { Self::spill_fp::<false>(core::ptr::from_mut(self).cast()) }
        register::euen::set_fpe(last_fpe);
    }

    #[inline]
    fn restore(&mut self) {
        if self.need_restore == 0 {
            return;
        }
        #[cfg(not(feature = "smp"))]
        let cpuid = 0;
        #[cfg(feature = "smp")]
        let cpuid = register::cpuid::read().core_id();
        if !unsafe { FP_ACTIVE[cpuid] } {
            return;
        }
        self.need_restore = 0;
        //warn!("FP restore");
        let last_fpe = register::euen::read().fpe();
        register::euen::set_fpe(true);
        unsafe { Self::reload_fp::<false>(core::ptr::from_ref(self).cast()) }
        register::euen::set_fpe(last_fpe);
    }

    fn yield_task(&mut self) {
        #[cfg(not(feature = "smp"))]
        let cpuid = 0;
        #[cfg(feature = "smp")]
        let cpuid = register::cpuid::read().core_id();
        unsafe { FP_ACTIVE[cpuid] = false; }
        if self.need_save != 0 {
            self.save();
            self.need_restore = 1;
        } else if self.signal_dirty != 0 {
            self.need_restore = 1;
        }
    }

    fn encounter_signal(&mut self) {
        self.save();
    }
}

impl KernelContext {
    fn new() -> Self {
        Self { sp: 0, ra: 0, s: [0usize; 9], fp: 0, tp: 0 }
    }
}

pub fn init() {
    // Both normal vectors use VS=0. The user-copy probe saves and restores VS.
    register::ecfg::set_vs(0);
    set_kernel_trap_entry();
}


#[inline]
pub fn set_kernel_trap_entry() {
    unsafe extern "C" {
        fn __trap_from_kernel();
    }
    register::eentry::set_eentry(__trap_from_kernel as usize);
}

#[inline]
pub fn set_user_trap_entry() {
    unsafe extern "C" {
        fn __trap_from_user();
    }
    register::eentry::set_eentry(__trap_from_user as usize);
}

/// # Safety
/// Only for an uninterrupted uniprocessor return following a completed
/// identity lookup. The saved syscall number and result must still be live.
#[inline(always)]
pub unsafe fn set_repeat_identity_entry() {
    unsafe extern "C" { fn __trap_repeat_identity(); }
    register::eentry::set_eentry(__trap_repeat_identity as usize);
}

/// # Safety
/// Arm only after validating the operation and all referenced memory.
/// Caller must discard the hint at any scheduling or signal boundary.
#[inline(always)]
pub unsafe fn set_repeat_checked_entry() {
    unsafe extern "C" { fn __trap_repeat_checked(); }
    unsafe { register::eentry::set_eentry(__trap_repeat_checked as usize); }
}

/// # Safety
/// UP only. The current task must own the kernel stack saved by __restore
/// and remain current until a complete trap or interrupt.
#[inline(always)]
pub unsafe fn set_resident_entry() {
    unsafe extern "C" { fn __trap_resident(); }
    unsafe { register::eentry::set_eentry(__trap_resident as usize); }
}

fn set_user_rw_trap_entry() {
    unsafe extern "C" {
        fn __user_rw_trap_vector();
    }
    register::eentry::set_eentry(__user_rw_trap_vector as usize);
    register::ecfg::set_vs(1);
}

pub unsafe fn try_read_user(uaddr: *const u8) -> Result<(), TrapType> {
    const LOAD_PAGE_FAULT: usize = 1;
    let mut is_ok: usize = ((uaddr as usize) & !(Constant::PAGE_SIZE - 1)) | 1;
    let ecode: usize;
    let old_eentry = register::eentry::read();
    let old_ecfg = register::ecfg::read();
    let _prmd: usize;
    set_user_rw_trap_entry();
    asm!(
        "
        .equ PRMD,  0x1
        csrrd {0}, PRMD
        ld.bu $zero, $a0, 0
        csrwr {0}, PRMD
        ",
        out(reg) _prmd,
        inlateout("$a0") is_ok,
        out("$a1") ecode,
        options(nostack, preserves_flags)
    );
    register::eentry::set_eentry(old_eentry.eentry());
    register::ecfg::set_vs(old_ecfg.vs());

    if is_ok == 0 {
        if ecode == LOAD_PAGE_FAULT {
            return Err(TrapType::LoadPageFault(uaddr as usize));
        } else {
            return Err(TrapType::Other);
        }
    }

    Ok(())
}

pub unsafe fn try_write_user(uaddr: *const u8) -> Result<(), TrapType> {
    const LOAD_PAGE_FAULT: usize = 1;
    const WRITE_PAGE_FAULT: usize = 2;
    const PAGE_MODIFY_FAULT: usize = 4;
    let mut is_ok: usize = uaddr as usize;
    let mut ecode: usize;
    let old_eentry = register::eentry::read();
    let old_ecfg = register::ecfg::read();
    let mut prmd: usize;
    set_user_rw_trap_entry();
    asm!(
        "
        .equ PRMD,  0x1
        csrrd {0}, PRMD
        ld.b $a1, $a0, 0
        st.b $a1, $a0, 0
        ",
        out(reg) prmd,
        inlateout("$a0") is_ok,
        out("$a1") ecode,
        options(nostack, preserves_flags)
    );

    if is_ok == 0 && ecode == PAGE_MODIFY_FAULT {
        match handle_page_modify_fault(uaddr as usize) {
            TrapType::Processed => {
                asm!(
                    "
                    .equ PRMD,  0x1
                    csrwr {0}, PRMD
                    ",
                    in(reg) prmd,
                    options(nostack, preserves_flags)
                );
                register::eentry::set_eentry(old_eentry.eentry());
                register::ecfg::set_lie(old_ecfg.lie());
                register::ecfg::set_vs(old_ecfg.vs());
                return Err(TrapType::StorePageFault(uaddr as usize));
            },
            _ => {}
        }
        asm!(
            "
            .equ PRMD,  0x1
            ld.b $a1, $a0, 0
            st.b $a1, $a0, 0
            csrwr {0}, PRMD
            ",
            in(reg) prmd,
            inlateout("$a0") is_ok,
            out("$a1") ecode,
            options(nostack, preserves_flags)
        );
    }
    
    register::eentry::set_eentry(old_eentry.eentry());
    register::ecfg::set_lie(old_ecfg.lie());
    register::ecfg::set_vs(old_ecfg.vs());
    

    if is_ok == 0 {
        if ecode == LOAD_PAGE_FAULT {
            return Err(TrapType::LoadPageFault(uaddr as usize));
        } else if ecode == WRITE_PAGE_FAULT {
            return Err(TrapType::StorePageFault(uaddr as usize));
        } else {
            return Err(TrapType::Other);
        }
    }
    
    Ok(())
} 


fn handle_page_modify_fault(badv: usize) -> TrapType {
    let va = VirtAddr::from(badv); //虚拟地址
    let vpn: VirtPageNum = va.floor(); //虚拟地址的虚拟页号
    let token = register::pgdl::read().base();
    let page_table = PageTable::from_token(token, FakeFrameAllocator);
    if let Some((pte, _)) = page_table.find_pte(vpn) { //获取页表项
        if !pte.flags().contains(MapPerm::W) {
            return TrapType::StorePageFault(badv);
        }
        pte.set_dirty(true);
    } else {
        return TrapType::Other;
    }
    unsafe {
        core::arch::asm!("dbar 0", "tlbsrch", "tlbrd",); //根据TLBEHI的虚双页号查询TLB对应项
    }
    let tlbidx = register::tlbidx::read(); //获取TLB项索引
    assert_eq!(tlbidx.ne(), false);
    if vpn.0 & 1 == 0 {
        register::tlbelo0::set_dirty(true);
    } else {
        register::tlbelo1::set_dirty(true);
    }

    unsafe {
        core::arch::asm!("tlbwr"); //重新将tlbelo写入tlb
    }
    
    TrapType::Processed
}

#[inline(never)]
fn get_trap_type() -> TrapType {
    let estat = register::estat::read();
    if estat.ecode() == 0xb {
        return TrapType::Syscall;
    }
    match estat.cause() {
        // LSX/LASX state is not enabled or saved by the kernel.
        Trap::Unknown if matches!(estat.ecode(), 0x10 | 0x11) => {
            TrapType::IllegalInstruction(register::era::read().raw())
        }
        Trap::Exception(Exception::Breakpoint) => TrapType::Breakpoint,
        Trap::Exception(Exception::Syscall) => TrapType::Syscall,
        Trap::Exception(Exception::LoadPageFault) => TrapType::LoadPageFault(register::badv::read().raw()),
        Trap::Exception(Exception::StorePageFault) => TrapType::StorePageFault(register::badv::read().raw()),
        Trap::Exception(Exception::FetchPageFault) => TrapType::InstructionPageFault(register::badv::read().raw()),
        Trap::Interrupt(Interrupt::Timer) => TrapType::Timer,
        Trap::Interrupt(Interrupt::HWI0) |
        Trap::Interrupt(Interrupt::HWI1) |
        Trap::Interrupt(Interrupt::HWI2) |
        Trap::Interrupt(Interrupt::HWI3) |
        Trap::Interrupt(Interrupt::HWI4) |
        Trap::Interrupt(Interrupt::HWI5) |
        Trap::Interrupt(Interrupt::HWI6) |
        Trap::Interrupt(Interrupt::HWI7) => TrapType::ExternalInterrupt,
        Trap::Exception(Exception::PageModifyFault) => {
            handle_page_modify_fault(register::badv::read().raw())
        },
        Trap::Exception(Exception::FloatingPointUnavailable) => {
            let cpuid = register::cpuid::read().core_id();
            unsafe { FP_ACTIVE[cpuid] = true; }
            TrapType::Processed
        },
        _ => {
            log::error!( 
                "TrapType::Other cause: {:?} badv: {:#x} badi: {:#x} era: {:#x}", 
                estat.cause(), 
                register::badv::read().raw(),
                register::badi::read().inst(),
                register::era::read().raw()
            );
            TrapType::Other
        }
    }
}

/// Re-enter userspace and return the trapped a0 for restart handling.
/// The entry vector saves it to the trap frame without clobbering it.
#[inline(always)]
pub fn restore(cx: &mut TrapContext) -> usize {
    unsafe extern "C" {
        fn __restore(cx: usize) -> usize;
    }
    unsafe { __restore(cx as *mut _ as _) }
}
