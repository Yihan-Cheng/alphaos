// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrapType {
    Other,
    Processed,
    Breakpoint,
    Syscall,
    Timer,
    ExternalInterrupt,
    StorePageFault(usize),
    LoadPageFault(usize),
    InstructionPageFault(usize),
    IllegalInstruction(usize),
}

pub trait TrapTypeHal: Sized {
    fn get() -> Self;

    fn get_debug() -> (Self, usize);
}

pub trait TrapContextHal {
    fn syscall_id(&self) -> usize;

    fn syscall_arg_nth(&self, n: usize) -> usize;

    fn arg_nth(&self, n: usize) -> usize;

    fn set_arg_nth(&mut self, n: usize, arg: usize);

    fn ret_nth(&self, n: usize) -> usize;

    fn set_ret_nth(&mut self, n: usize, ret: usize);

    fn ra(&mut self) -> &mut usize;

    fn sp(&mut self) -> &mut usize;

    fn tp(&mut self) -> &mut usize;

    fn sepc(&mut self) -> &mut usize;

    fn app_init_context(entry: usize, sp: usize, argc: usize, argv: usize, envp: usize) -> Self;

    fn save_to(&mut self, idx: usize, v: usize);

    fn load_from(&mut self, idx: usize) -> usize;

    fn mark_fx_save(&mut self);

    fn fx_yield_task(&mut self);

    fn fx_encounter_signal(&mut self);

    fn fx_restore(&mut self);

    // fn save_last_user_arg0(&mut self);

    // fn restore_last_user_arg0(&mut self);
} 
pub trait FloatContextHal {
    fn new() -> Self;

    fn save(&mut self);

    fn restore(&mut self);

    fn yield_task(&mut self);

    fn encounter_signal(&mut self);
}

#[macro_export]
macro_rules! define_kernel_trap_handler {
    ($fn: ident) => {
        /// hal_kernel_trap_handler_for_arch
        #[unsafe(export_name = "kernel_trap_handler")]
        pub fn __hal_kernel_trap_handler() {
            $fn()
        }
    };
}

#[macro_export]
macro_rules! define_user_trap_handler {
    ($fn: ident) => {
        /// hal_user_trap_handler
        #[unsafe(export_name = "user_trap_handler")]
        pub async fn __hal_user_trap_handler() {
            $fn().await;
        }
    };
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


/// A verified operation can outlive one synchronous return only on UP.
/// No user register ever supplies a kernel pointer. A miss discards the
/// entire recipe before executing another syscall, interrupt or fault.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Repeat {
    pub fd_or_signo: usize,
    pub kind: usize,
    pub address: usize,
    pub extra: usize,
    pub data: [usize; 16],
}

impl Repeat {
    pub const EMPTY: Self = Self {
        fd_or_signo: 0, kind: 0, address: 0, extra: 0, data: [0; 16],
    };
    pub const DISCARD: usize = 1;
    pub const ZERO: usize = 2;
    pub const ATTR: usize = 3;
    pub const ACTION: usize = 4;
    pub const DIRECT_ATTR: usize = 5;
    pub const EXTENDED_ATTR: usize = 6;
    /// Same-fd short transfers and absolute seeks only. A full trap,
    /// including descriptor mutations and IRQs, discards the translation.
    pub const FILE_IO: usize = 7;
    /// Non-faulting local datagrams and byte streams. Checked spans,
    /// UDP address translations and a borrowed TCP or UDP endpoint expire
    /// before any other syscall, interrupt, suspension or fault.
    pub const LOCAL_IO: usize = 8;
    /// Only a small forward extension of the active private heap.
    pub const HEAP_GROW: usize = 9;
    /// Nonempty single-set pselect with only always-ready descriptors.
    pub const READY_SET: usize = 10;
    /// One new private tmpfs open on UP. A full trap must materialize
    /// its descriptor before resetting this discriminator.
    pub const TMP_OPEN: usize = 11;
    /// Identical checked writev ranges, in-page appends to a private
    /// tmpfs page only. No fd, VM or namespace changes between hits.
    pub const TMP_IOV: usize = 12;
}

impl TrapContext {
    /// The running thread may have newer registers than its saved image.
    /// The child must load its snapshot, never save the previous occupant.
    /// Fill the final slot directly, avoiding a second on-stack frame.
    #[inline(always)]
    pub fn fork_context_into(&mut self, dst: &mut core::mem::MaybeUninit<Self>) {
        self.user_fx.save();
        // Both ABIs place the transient recipe directly after the FP
        // snapshot. Do not copy the parent's borrowed addresses just
        // to clear them again. Keep the saved syscall argument intact.
        const PREFIX: usize = core::mem::offset_of!(TrapContext, repeat);
        const _: () = assert!(PREFIX + size_of::<Repeat>()
            == core::mem::offset_of!(TrapContext, stored)
            && PREFIX + size_of::<Repeat>() + size_of::<usize>() == size_of::<TrapContext>());
        // SAFETY: distinct exclusive references, repr(C) layout checked
        // above. Copy the complete prefix (including FP padding) as bytes.
        // Write both remaining fields before accessing any child state.
        unsafe {
            let child = dst.as_mut_ptr();
            core::ptr::copy_nonoverlapping(core::ptr::from_ref(self).cast::<u8>(),
                child.cast::<u8>(), PREFIX);
            core::ptr::addr_of_mut!((*child).repeat).write(Repeat::EMPTY);
            core::ptr::addr_of_mut!((*child).stored).write(self.stored);
            (*child).user_fx.need_restore = 1;
        }
    }
}
