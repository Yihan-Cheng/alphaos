use core::arch::asm;

use log::info;
use riscv::register::{scause::{self, Exception, Interrupt, Trap}, sepc, sstatus::{self, Sstatus, FS, SPP}, stval, stvec::{self, TrapMode}};

use crate::instruction::{Instruction, InstructionHal};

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


impl TrapTypeHal for TrapType {
    #[inline(always)]
    fn get() -> Self {
        // The user vector still has interrupts masked. Only exceptional
        // exits need the complete cause decoder and fault address.
        if scause::read().bits() == 8 { Self::Syscall } else { get_trap_type() }
    }

    fn get_debug() -> (Self, usize) {
        (get_trap_type(), riscv::register::sepc::read())
    }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct TrapContext {
    /// user-to-kernel should save:
    /// general regs[0..31]
    pub(crate) x: [usize; 32],
    /// CSR sstatus      
    pub(crate) sstatus: Sstatus, // 32
    // pub sstatus: usize, // 32
    /// CSR sepc
    pub(crate) sepc: usize, // 33

    /// Unlike rCore-tutorial, we don't need to save
    /// trap_handler here, since we will trap back to kernel
    /// and go to trap handler by reloading kernel's ra(through __trap_from_user).
    // pub trap_handler: usize,

    /// kernel-to-user should save:
    ///
    pub(crate) kernel_sp: usize, // 34
    ///
    pub(crate) kernel_ra: usize, // 35
    ///
    pub(crate) kernel_s: [usize; 12], // 36 - 47
    ///
    pub(crate) kernel_fp: usize, // 48
    ///
    pub(crate) kernel_tp: usize, // 49
    /// float registers
    pub(crate) user_fx: FloatContext, 
    /// used in multi_core
    pub repeat: super::Repeat,
    pub(crate) stored: usize,
    // /// used for signal, when using SA_RESTART flag, need to restore last user arg0
    // pub(crate) last_user_arg0: usize,
}

impl TrapContext {
    /// Complete integer state at a full exception boundary.
    pub fn integer_state(&mut self) -> &mut [usize; 32] { &mut self.x }
}

impl TrapContextHal for TrapContext {
    #[inline]
    fn syscall_id(&self) -> usize {
        self.x[17]
    }

    #[inline]
    fn syscall_arg_nth(&self, n: usize) -> usize {
        assert!(n < 6);
        self.x[10 + n]
    }

    fn arg_nth(&self, n: usize) -> usize {
        if n < 8 {
            self.x[10 + n]
        } else {
            todo!()
        }
    }

    fn set_arg_nth(&mut self, n: usize, arg: usize) {
        if n < 8 {
            self.x[10 + n] = arg
        } else {
            todo!()
        }
    }

    fn sp(&mut self) -> &mut usize {
        &mut self.x[2]
    }

    #[inline]
    fn sepc(&mut self) -> &mut usize {
        &mut self.sepc
    }

    fn app_init_context(
        entry: usize,
        sp: usize,
        argc: usize,
        argv: usize,
        envp: usize,
    ) -> Self {
        // set CPU privilege to User with interrupts enabled after trapping back
        unsafe {
            sstatus::set_spp(SPP::User);
            sstatus::set_spie();
            Instruction::disable_interrupt();
        }
        let mut sstatus_val = sstatus::read();
        // Reset FS from Dirty (0b11) to Clean (0b10) so new tasks do not trigger
        // spurious FP saves before executing any floating-point instruction.
        if sstatus_val.fs() == FS::Dirty {
            let bits: usize = unsafe { core::mem::transmute(sstatus_val) };
            sstatus_val = unsafe { core::mem::transmute((bits & !(0b11 << 13)) | (0b10 << 13)) };
        }
        let mut cx = Self {
            x: [0; 32],
            sstatus: sstatus_val,
            sepc: entry,
            // saved in ___restore
            kernel_sp: 0,
            kernel_ra: 0,
            kernel_s: [0; 12],
            kernel_fp: 0,
            kernel_tp: 0,
            user_fx: FloatContext::new(),
            repeat: super::Repeat::EMPTY,
            stored: 0,
            // last_user_arg0: 0,
        };
        *cx.sp() = sp;
        cx.set_arg_nth(0, argc);
        cx.set_arg_nth(1, argv);
        cx.set_arg_nth(2, envp);
        cx
    }
    
    #[inline]
    fn ret_nth(&self, n: usize) -> usize {
        if n < 2 {
            self.x[10 + n]
        } else {
            todo!()
        }
    }
    
    #[inline]
    fn set_ret_nth(&mut self, n: usize, ret: usize) {
        if n < 2 {
            self.x[10 + n] = ret;
        } else {
            todo!()
        }
    }
    
    fn save_to(&mut self, idx: usize, v: usize) {
        assert!(idx == 0);
        self.stored = v;
    }
    
    fn load_from(&mut self, idx: usize) -> usize {
        assert!(idx == 0);
        self.stored
    }
    
    fn tp(&mut self) -> &mut usize {
        &mut self.x[4]
    }
    
    fn ra(&mut self) -> &mut usize {
        &mut self.x[1]
    }
    
    #[inline]
    fn mark_fx_save(&mut self) {
        // A clean return must not clear pending state from an older trap.
        if self.sstatus.fs() == FS::Dirty {
            self.user_fx.need_save = 1;
            self.user_fx.signal_dirty = 1;
        }
    }
    
    #[inline]
    fn fx_restore(&mut self) {
        self.user_fx.restore();
    }

    #[inline]
    fn fx_yield_task(&mut self) {
        self.user_fx.yield_task();
        // After saving (or when clean), mark saved sstatus.FS = Clean (0b10)
        // so __restore re-enters userspace with FS=Clean. If userspace touches
        // no FP registers in its next slice, hardware leaves FS=Clean and
        // avoids a redundant 32-register fsd save on the next switch.
        if self.sstatus.fs() == FS::Dirty {
            let bits: usize = unsafe { core::mem::transmute(self.sstatus) };
            self.sstatus = unsafe { core::mem::transmute((bits & !(0b11 << 13)) | (0b10 << 13)) };
        }
    }

    fn fx_encounter_signal(&mut self){
        self.user_fx.encounter_signal();
    }

    // fn save_last_user_arg0(&mut self) {
    //     self.last_user_arg0 = self.x[10];
    // }

    // fn restore_last_user_arg0(&mut self) {
    //     self.x[10] = self.last_user_arg0;
    // }
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct FloatContext {
    pub fx: [f64; 32],  // 50-81
    pub fcsr: u32,       
    pub need_save: u8,
    pub need_restore: u8,
    pub signal_dirty: u8,
}

impl FloatContext {
    // Safety: FP enabled, current task owns the registers, and base
    // addresses the complete aligned kernel or pinned user FP image.
    #[inline(always)]
    pub(crate) unsafe fn spill_fp(base: *mut u8) {
        unsafe {
            let mut _t: usize = 1; // as long as not x0
            asm!("
            fsd  f0,  0*8({0})
            fsd  f1,  1*8({0})
            fsd  f2,  2*8({0})
            fsd  f3,  3*8({0})
            fsd  f4,  4*8({0})
            fsd  f5,  5*8({0})
            fsd  f6,  6*8({0})
            fsd  f7,  7*8({0})
            fsd  f8,  8*8({0})
            fsd  f9,  9*8({0})
            fsd f10, 10*8({0})
            fsd f11, 11*8({0})
            fsd f12, 12*8({0})
            fsd f13, 13*8({0})
            fsd f14, 14*8({0})
            fsd f15, 15*8({0})
            fsd f16, 16*8({0})
            fsd f17, 17*8({0})
            fsd f18, 18*8({0})
            fsd f19, 19*8({0})
            fsd f20, 20*8({0})
            fsd f21, 21*8({0})
            fsd f22, 22*8({0})
            fsd f23, 23*8({0})
            fsd f24, 24*8({0})
            fsd f25, 25*8({0})
            fsd f26, 26*8({0})
            fsd f27, 27*8({0})
            fsd f28, 28*8({0})
            fsd f29, 29*8({0})
            fsd f30, 30*8({0})
            fsd f31, 31*8({0})
            csrr {1}, fcsr
            sw  {1}, 32*8({0})
        ", in(reg) base,
           inout(reg) _t
            );
        };
    }

    // Safety: FP enabled, current task owns the registers, and base
    // addresses the complete aligned kernel or pinned user FP image.
    #[inline(always)]
    pub(crate) unsafe fn reload_fp(base: *const u8) {
        unsafe {
            let mut _t: usize = 1; // as long as not x0
            asm!("
            fld  f0,  0*8({0})
            fld  f1,  1*8({0})
            fld  f2,  2*8({0})
            fld  f3,  3*8({0})
            fld  f4,  4*8({0})
            fld  f5,  5*8({0})
            fld  f6,  6*8({0})
            fld  f7,  7*8({0})
            fld  f8,  8*8({0})
            fld  f9,  9*8({0})
            fld f10, 10*8({0})
            fld f11, 11*8({0})
            fld f12, 12*8({0})
            fld f13, 13*8({0})
            fld f14, 14*8({0})
            fld f15, 15*8({0})
            fld f16, 16*8({0})
            fld f17, 17*8({0})
            fld f18, 18*8({0})
            fld f19, 19*8({0})
            fld f20, 20*8({0})
            fld f21, 21*8({0})
            fld f22, 22*8({0})
            fld f23, 23*8({0})
            fld f24, 24*8({0})
            fld f25, 25*8({0})
            fld f26, 26*8({0})
            fld f27, 27*8({0})
            fld f28, 28*8({0})
            fld f29, 29*8({0})
            fld f30, 30*8({0})
            fld f31, 31*8({0})
            lw  {1}, 32*8({0})
            csrw fcsr, {1}
        ", in(reg) base,
           inout(reg) _t
            );
        }
    }
}

impl FloatContextHal for FloatContext {
    fn new() -> Self{
        Self { need_restore: 1, ..unsafe { core::mem::zeroed() } }
    }
    fn save(&mut self) {
        if self.need_save == 0 {
            return;
        }
        self.need_save = 0;
        //log::warn!("FP save");
        unsafe { Self::spill_fp(core::ptr::from_mut(self).cast()) }
    }
    fn yield_task(&mut self) {
        if self.need_save != 0 {
            self.save();
            self.need_restore = 1;
        } else if self.signal_dirty != 0 {
            self.need_restore = 1;
        }
    }

    fn encounter_signal(&mut self){
        self.save();
    }

    #[inline]
    fn restore(&mut self) {
        if self.need_restore == 0 {
            return;
        }
        self.need_restore = 0;
        //log::warn!("FP restore");
        //println!("{:#x}", self as *mut Self as usize);
        unsafe { Self::reload_fp(core::ptr::from_ref(self).cast()) }
    }
}

pub fn init() {
    unsafe {
        sstatus::set_sum();
    }
    set_kernel_trap_entry();
}


#[inline]
pub fn set_kernel_trap_entry() {
    unsafe extern "C" {
        fn __trap_from_kernel();
    }
    unsafe {
        stvec::write(__trap_from_kernel as usize, TrapMode::Direct);
    }
}

#[inline]
pub fn set_user_trap_entry() {
    unsafe extern "C" {
        fn __trap_from_user();
    }
    unsafe {
        stvec::write(__trap_from_user as usize, TrapMode::Direct);
    }
}

/// # Safety
/// Only for an uninterrupted uniprocessor return following a completed
/// identity lookup. The saved syscall number and result must still be live.
#[inline(always)]
pub unsafe fn set_repeat_identity_entry() {
    unsafe extern "C" { fn __trap_repeat_identity(); }
    unsafe { stvec::write(__trap_repeat_identity as usize, TrapMode::Direct); }
}

/// # Safety
/// Arm only after validating the operation and all referenced memory.
/// Caller must discard the hint at any scheduling or signal boundary.
#[inline(always)]
pub unsafe fn set_repeat_checked_entry() {
    unsafe extern "C" { fn __trap_repeat_checked(); }
    unsafe { stvec::write(__trap_repeat_checked as usize, TrapMode::Direct); }
}

/// # Safety
/// UP only. The current task must own the kernel stack saved by __restore
/// and remain current until a complete trap or interrupt.
#[inline(always)]
pub unsafe fn set_resident_entry() {
    unsafe extern "C" { fn __trap_resident(); }
    unsafe { stvec::write(__trap_resident as usize, TrapMode::Direct); }
}

fn set_user_rw_trap_entry() {
    unsafe extern "C" {
        fn __user_rw_trap_vector();
    }
    unsafe {
        stvec::write(__user_rw_trap_vector as usize, TrapMode::Vectored);
    }
}


pub unsafe fn try_read_user(uaddr: *const u8) -> Result<(), TrapType> {
    const LOAD_PAGE_FAULT: usize = 13;
    let mut is_ok: usize = uaddr as usize;
    let mut scause: usize;
    let old_entry = stvec::read();
    let old_sstatus: usize;
    set_user_rw_trap_entry();
    asm!(
        "
        csrr {0}, sstatus
        lbu a1, 0(a0)
        ",
        out(reg) old_sstatus,
        inlateout("a0") is_ok,
        out("a1") scause,
        options(nostack, preserves_flags)
    );
    asm!(
        "
        csrw sstatus, {0}
        ",
        in(reg) old_sstatus,
        options(nostack, preserves_flags)
    );
    unsafe {
        stvec::write(old_entry.address(), old_entry.trap_mode().unwrap());
    }

    if is_ok == 0 {
        if scause == LOAD_PAGE_FAULT {
            return Err(TrapType::LoadPageFault(uaddr as usize));
        } else {
            return Err(TrapType::Other);
        }
    }

    Ok(())
}

pub unsafe fn try_write_user(uaddr: *const u8) -> Result<(), TrapType> {
    const LOAD_PAGE_FAULT: usize = 13;
    const WRITE_PAGE_FAULT: usize = 15;
    let mut is_ok: usize = uaddr as usize;
    let mut scause: usize;
    let old_entry = stvec::read();
    let old_sstatus: usize;
    set_user_rw_trap_entry();
    asm!(
        "
        csrr {0}, sstatus
        lbu a1, 0(a0)
        sb  a1, 0(a0)
        ",
        out(reg) old_sstatus,
        inlateout("a0") is_ok,
        out("a1") scause,
        options(nostack, preserves_flags)
    );
    asm!(
        "
        csrw sstatus, {0}
        ",
        in(reg) old_sstatus,
        options(nostack, preserves_flags)
    );
    unsafe {
        stvec::write(old_entry.address(), old_entry.trap_mode().unwrap());
    }

    if is_ok == 0 {
        if scause == LOAD_PAGE_FAULT {
            return Err(TrapType::LoadPageFault(uaddr as usize));
        } else if scause == WRITE_PAGE_FAULT {
            return Err(TrapType::StorePageFault(uaddr as usize));
        } else {
            return Err(TrapType::Other);
        }
    }
    
    Ok(())
} 


#[inline(never)]
fn get_trap_type() -> TrapType {
    let scause = scause::read();

    match scause.cause() {
        Trap::Exception(Exception::Breakpoint) => TrapType::Breakpoint,
        Trap::Exception(Exception::UserEnvCall) => TrapType::Syscall,
        Trap::Exception(Exception::LoadPageFault) => TrapType::LoadPageFault(stval::read()),
        Trap::Exception(Exception::StorePageFault) => TrapType::StorePageFault(stval::read()),
        Trap::Exception(Exception::InstructionPageFault) => TrapType::InstructionPageFault(stval::read()),
        Trap::Exception(Exception::IllegalInstruction) => TrapType::IllegalInstruction(stval::read()),
        Trap::Interrupt(Interrupt::SupervisorTimer) => TrapType::Timer,
        Trap::Interrupt(Interrupt::SupervisorExternal) => TrapType::ExternalInterrupt,
        _ => {
            info!("scause: {:?}, stval: {:x} sepc: {:x}", scause.cause(), stval::read(), sepc::read());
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
