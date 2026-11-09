//! Actual U-mode one-page write re-observation, private kernel, no filesystem dependency.
use hal::{addr::{PhysPageNumHal,RangePPNHal,VirtAddr,VirtAddrHal},pagetable::{PageTableHal,PageTableEntryHal,MapPerm,PageLevel},instruction::{Instruction,InstructionHal},trap::{TrapContext,TrapContextHal,TrapType,TrapTypeHal}};
use crate::mm::{allocator::frames_alloc_clean,vm::KernVmSpaceHal,KVMSPACE};
#[cfg(target_arch="riscv64")]
core::arch::global_asm!(".section .text\n.option push\n.option norvc\n.align 2\n.global s4_user_start\n.global s4_user_end\ns4_user_start:\nlbu a2,0(a0)\necall\nsb a1,0(a0)\necall\ns4_user_end:\n.option pop");
#[cfg(target_arch="loongarch64")]
core::arch::global_asm!(".section .text\n.align 2\n.global s4_user_start\n.global s4_user_end\ns4_user_start:\nld.bu $a2,$a0,0\nsyscall 0\nst.b $a1,$a0,0\nsyscall 0\ns4_user_end:");
unsafe extern "C"{fn s4_user_start();fn s4_user_end();}
fn enter(cx:&mut TrapContext)->TrapType{hal::trap::set_user_trap_entry();hal::trap::restore(cx);hal::trap::set_kernel_trap_entry();TrapType::get_debug().0}
fn barrier(){unsafe{Instruction::tlb_flush_all();}}
pub fn run()->!{
 unsafe{Instruction::disable_interrupt();}
 let mut space=KVMSPACE.lock().to_user();let code=frames_alloc_clean(1).unwrap();let data=frames_alloc_clean(1).unwrap();
 let bytes=unsafe{core::slice::from_raw_parts(s4_user_start as *const u8,s4_user_end as usize-s4_user_start as usize)};
 code.range_ppn.get_slice_mut::<u8>()[..bytes.len()].copy_from_slice(bytes);data.range_ppn.get_slice_mut::<u8>()[0]=7;
 let code_va=0x10000usize;let data_va=0x20000usize;
 space.s4_page_table_mut().map(VirtAddr(code_va).floor(),code.range_ppn.start,MapPerm::U|MapPerm::R|MapPerm::X,PageLevel::Small).unwrap();
 space.s4_page_table_mut().map(VirtAddr(data_va).floor(),data.range_ppn.start,MapPerm::U|MapPerm::R|MapPerm::W,PageLevel::Small).unwrap();
 space.enable();barrier();
 #[cfg(target_arch="riscv64")]unsafe{core::arch::asm!("fence.i");}
 #[cfg(target_arch="loongarch64")]unsafe{core::arch::asm!("ibar 0");}
 let mut cx=TrapContext::app_init_context(code_va,0x30000,0,0,0);cx.set_arg_nth(0,data_va);cx.set_arg_nth(1,11);
 // Negative control: W remains enabled. LA PME may grant D inside HAL with no software notice.
 let pte=space.get_page_table().find_pte(VirtAddr(data_va).floor()).unwrap().0;pte.set_dirty(false);barrier();
 assert_eq!(enter(&mut cx),TrapType::Syscall);*cx.sepc()+=4;
 let mut processed=0;loop{let t=enter(&mut cx);if t==TrapType::Processed{processed+=1;continue;}assert_eq!(t,TrapType::Syscall);break;}
 assert_eq!(data.range_ppn.get_slice::<u8>()[0],11);
 hal::println!("S4_GB1_CONTROL no_reprotect=1 software_notice=0 actual_user_store=1 hal_processed={}",processed);
 let mut notices=0;
 for round in 1..=6{
  let pte=space.get_page_table().find_pte(VirtAddr(data_va).floor()).unwrap().0;pte.set_writable(false).set_dirty(false);barrier();
  hal::println!("S4_GB1_EVENT round={} event=arm writable={} dirty={} tlb_flushed=1",round,pte.is_writable()as u8,pte.is_dirty()as u8);
  *cx.sepc()=code_va;cx.set_arg_nth(1,(round*19+13)as usize);
  assert_eq!(enter(&mut cx),TrapType::Syscall);*cx.sepc()+=4; // actual U-mode read before each write
  let pte=space.get_page_table().find_pte(VirtAddr(data_va).floor()).unwrap().0;
  assert!(!pte.is_writable());let before=data.range_ppn.get_slice::<u8>()[0];
  let trap=enter(&mut cx);assert_eq!(trap,TrapType::StorePageFault(data_va));
  assert!(!pte.is_writable());assert_eq!(data.range_ppn.get_slice::<u8>()[0],before);
  notices+=1;hal::println!("S4_GB1_EVENT round={} event=notice seq={} writable=0 content_unchanged=1 trap={:?}",round,notices,trap);
  // Observer has recorded this write BEFORE hardware permission is granted.
  assert_eq!(notices,round);pte.set_writable(true).set_dirty(true);barrier();
  hal::println!("S4_GB1_EVENT round={} event=grant notice_seq={} writable=1 dirty=1",round,notices);
  assert_eq!(enter(&mut cx),TrapType::Syscall);let expected=(round*19+13)as u8;assert_eq!(data.range_ppn.get_slice::<u8>()[0],expected);
  pte.set_writable(false).set_dirty(false);barrier();let mut snapshot=[0u8;4096];snapshot.copy_from_slice(data.range_ppn.get_slice());assert_eq!(snapshot[0],expected);
  hal::println!("S4_GB1_EVENT round={} event=snapshot-complete byte={} writable={} tlb_flushed=1",round,snapshot[0],pte.is_writable()as u8);
 }
 hal::println!("S4_GB1_PASS rounds=6 notices={} actual_user_read_first=1 real_traps=1 notice_before_grant=1 single_page=1 filesystem_dependency=0",notices);
 unsafe{Instruction::shutdown(false)}
}
