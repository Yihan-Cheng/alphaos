// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//!Implementation of [`Processor`] and Intersection of control flow
use core::arch::asm;
use core::sync::atomic::{AtomicU64, AtomicUsize};
use crate::sync::mutex::SpinNoIrqLock;
use crate::task::task::{new_shared, Shared, TaskControlBlock, TaskStatus};
use crate::sync::UPSafeCell;
use crate::processor::context::EnvContext;
use alloc::sync::Arc;
use hal::instruction::{Instruction, InstructionHal};
use hal::pagetable::PageTableHal;
use hal::println;
use hal::trap::{TrapContext, TrapContextHal};
use crate::mm::vm::KernVmSpaceHal;
use lazy_static::*;
use log::*;
use crate::mm::{self, KVMSPACE};
use hal::board::MAX_PROCESSORS;
/// Publish a CPU after its local scheduler state is initialized.
#[cfg(feature = "smp")]
static ONLINE_PROCESSORS: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "smp")]
pub fn online_processor_mask() -> usize {
    ONLINE_PROCESSORS.load(core::sync::atomic::Ordering::Acquire)
}
#[cfg(not(feature = "smp"))]
pub fn online_processor_mask() -> usize {
    1 << Instruction::get_tp()
}
pub static mut PROCESSORS: [Processor; MAX_PROCESSORS] = [const { Processor::new() }; MAX_PROCESSORS]; 
#[cfg(feature = "smp")]
use super::schedule::TaskLoadTracker;
///Processor management structure
pub struct Processor {
    id: usize,
    ///The task currently executing on the current processor
    #[cfg(feature = "smp")]
    current: Option<Arc<TaskControlBlock>>,
    #[cfg(not(feature = "smp"))]
    current: Option<core::ptr::NonNull<Arc<TaskControlBlock>>>,
    env: EnvContext,
    #[cfg(feature = "smp")]
    /// counter to decide whether to schedule
    pub counter: AtomicUsize,
    #[cfg(feature = "smp")]
    /// sche_entity for rq
    pub sche_entity: Option<Shared<TaskLoadTracker>>,
    /// the cpu timeline
    pub timeline: AtomicU64
}
#[cfg(feature = "smp")]
#[macro_export]
/// unwrap first then call the method with the closure
macro_rules! generate_unwrap_with_methods {
    ($($name:ident : $ty:ty),+) => {
        paste::paste! {
            $(
                #[allow(unused)]
                /// with method for Shared<$ty>, takes a closure and returns a reference to the inner value
                pub fn [<unwrap_with_ $name>]<T>(&self, f: impl FnOnce(&$ty) -> T) -> T {
                    log::trace!("with_{}", stringify!($name));
                    f(&self.$name.as_ref().unwrap().lock())
                }
                #[allow(unused)]
                /// with  mut method for Shared<$ty>, takes a closure and returns a mutable reference to the inner value
                pub fn [<unwrap_with_mut_ $name>]<T>(&mut self, f: impl FnOnce(&mut $ty) -> T) -> T {
                    log::trace!("with_mut_{}", stringify!($name));
                    f(&mut self.$name.as_mut().unwrap().lock())
                }
            )+
        }
    };
}

impl Processor {
    ///Create an empty Processor
    pub const fn new() -> Self {
        Self {
            id: 0,
            current: None,
            env: EnvContext::new(),
            #[cfg(feature = "smp")]
            counter: AtomicUsize::new(0),
            #[cfg(feature = "smp")]
            sche_entity: None,
            timeline: AtomicU64::new(0),
        }
    }
    /// Get the id of the current processor
    pub fn id(&self) -> usize {
        self.id
    }
    /// set the id of the current processor
    pub fn set_id(&mut self, id: usize) {
        self.id = id;
    }
    ///Get current task in cloning semanteme
    #[inline(always)]
    pub fn current(&self) -> Option<&Arc<TaskControlBlock>> {
        #[cfg(feature = "smp")]
        {
            self.current.as_ref()
        }
        #[cfg(not(feature = "smp"))]
        {
            // The pinned user future owns this Arc for the entire poll.
            self.current.map(|ptr| unsafe { ptr.as_ref() })
        }
    }
    /// Set current task
    #[cfg(feature = "smp")]
    pub fn set_current(&mut self, task:Arc<TaskControlBlock>) {
        self.current = Some(task);
    }
    /// Set current task by pinned reference without touching the Arc refcount.
    #[cfg(not(feature = "smp"))]
    #[inline(always)]
    pub fn set_current_ref(&mut self, task: &Arc<TaskControlBlock>) {
        self.current = Some(core::ptr::NonNull::from(task));
    }
    /// judge whether cuurent is None
    pub fn has_current(&self) -> bool {
        self.current.is_some()
    }
    /// Get the mutable reference to the environment of the current task
    pub fn env_mut(&mut self) -> &mut EnvContext {
        &mut self.env
    }
    /// get the reference to the environment of the current task
    pub fn env(&self) -> &EnvContext {
        &self.env
    }
    fn change_env(&self, env: &EnvContext) {
        self.env().change_env(env);
    }
    #[cfg(feature = "smp")]
    generate_unwrap_with_methods!(sche_entity: TaskLoadTracker);
    #[cfg(feature = "smp")]
    /// initialize sche entity for rq
    pub fn initial_sche_entity(&mut self){
        self.sche_entity = Some(new_shared(TaskLoadTracker::new()));
    }
    /// get current cpu timeline 
    pub fn get_current_timeline(&self) -> u64 {
        self.timeline.load(core::sync::atomic::Ordering::SeqCst)
    }
    /// adjust current timeline
    pub fn add_current_timeline(&self, added_timeline: u64) {
        let current_timeline = self.get_current_timeline();
        let new_timeline = current_timeline.wrapping_add(added_timeline);
        self.timeline.store(new_timeline, core::sync::atomic::Ordering::SeqCst);
    }
    /**
     * used in following circumstances: 
     * 1. when a task switch out
     * 2. when a task became zombie
     * 3. every time we call rq_task_clock()
     */
    pub fn update_current_timeline(&mut self){
        let current = self.current().unwrap();
        self.add_current_timeline(current.time_recorder().processor_time().as_micros() as u64);
    }
    /// get runqueue task clock
    pub fn rq_task_clock(&mut self) -> u64 {
        self.update_current_timeline();
        self.get_current_timeline()
    }
}
/// current running task of the current processsor
#[inline]
pub fn current_task() -> Option<&'static Arc<TaskControlBlock>> {
    current_processor().current()
}
///Get token of the address space of current task
pub fn current_user_token(processor: &Processor) -> usize {
    let task = processor.current().unwrap();
    let token = task.get_user_token();
    token
}
///Get the mutable reference to trap context of current task
pub fn current_trap_cx(processor: &Processor) -> &mut TrapContext {
    processor.current()
        .unwrap()
        .get_trap_cx()
}

/// Switch to the given task ,change page_table temporarily
#[inline]
pub fn switch_to_current_task(processor: &mut Processor, task: &mut Arc<TaskControlBlock>, _env: &mut EnvContext) {
    #[cfg(feature = "smp")]
    unsafe { Instruction::disable_interrupt(); }
    #[cfg(feature = "smp")]
    processor.set_current(Arc::clone(task));
    #[cfg(not(feature = "smp"))]
    processor.set_current_ref(task);
    #[cfg(feature = "smp")]
    task.set_processor_id(processor.id());
    task.time_recorder().record_switch_in();
    unsafe {
        task.switch_page_table();
        #[cfg(feature = "smp")]
        Instruction::enable_interrupt();
    }
}

/// Switch out current task,change page_table back to kernel_space
#[inline]
pub fn switch_out_current_task(processor: &mut Processor, _env: &mut EnvContext) {
    #[cfg(feature = "smp")]
    unsafe { Instruction::disable_interrupt(); }
    // On single-core, every user page table maps the full kernel high-half.
    // Defer switching page tables until the next user task activates (or
    // UserVmSpace::drop detaches an active page table), avoiding redundant TLB flushes.
    #[cfg(feature = "smp")]
    KVMSPACE.lock().enable();
    let current = processor.current().unwrap();
    current.time_recorder().record_switch_out();
    #[cfg(feature = "smp")]
    processor.add_current_timeline(current.time_recorder().processor_time().as_micros() as u64);
    // float_pointer saved, marked restore is needed
    current.get_trap_cx().fx_yield_task();
    processor.current = None;
    #[cfg(feature = "smp")]
    unsafe { Instruction::enable_interrupt(); }
}
/// Switch to the kernel task,change sum bit temporarily
pub fn switch_to_current_kernel(processor: &mut Processor, env: &mut EnvContext) {
    unsafe{ Instruction::disable_interrupt();}
    processor.change_env(env);
    core::mem::swap(processor.env_mut(), env);
    unsafe{ Instruction::enable_interrupt()};
}

// multi processor support methods
/// get processor by id
pub fn get_processor(id:usize) -> &'static mut Processor {
    unsafe {&mut PROCESSORS[id]}
}

/// set processor by id and the move tp point to this processor
pub fn set_processor(id:usize) {
    let processor = get_processor(id);
    processor.set_id(id);
    #[cfg(feature = "smp")]
    processor.initial_sche_entity();
    #[cfg(feature = "smp")]
    ONLINE_PROCESSORS.fetch_or(1 << id, core::sync::atomic::Ordering::Release);
    processor as *const _ as usize;
}

/// get current processor
#[inline(always)]
pub fn current_processor() -> &'static mut Processor {
    #[cfg(not(feature = "smp"))]
    {
        unsafe { &mut PROCESSORS[0] }
    }
    #[cfg(feature = "smp")]
    {
        get_processor(Instruction::get_tp())
    }
} 

#[inline(always)]
pub fn current_processor_id() -> usize {
    #[cfg(not(feature = "smp"))]
    {
        0
    }
    #[cfg(feature = "smp")]
    {
        Instruction::get_tp()
    }
}

pub fn init(id: usize){
    info!("init processor {}", id);
    set_processor(id);
}