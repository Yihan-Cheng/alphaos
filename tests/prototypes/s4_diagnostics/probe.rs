//! Targeted ordinary-sync / startup diagnosis. No recovery or production repair.
use alloc::{boxed::Box,sync::Arc};
use lwext4_rust::{bindings::*,Ext4BlockWrapper,KernelDevOp};
use crate::{devices::{BlockDevice,Device,DeviceMajor,DEVICE_MANAGER},fs::ext4::Disk};
pub fn deny_heap()->bool{false}pub fn deny_frames()->bool{false}pub fn shared(){}pub fn background(){}
#[repr(C)]#[derive(Default)]struct View{mem_sb:u32,disk_sb:u32,raw_bg:u32,bitmap_free:u32}
extern "C"{fn diag_mount(b:*mut ext4_blockdev)->i32;fn diag_view(v:*mut View)->i32;fn diag_unmount()->i32;}
fn view(label:&str)->View{let mut v=View::default();assert_eq!(unsafe{diag_view(&mut v)},0);hal::println!("S4_DIAG_COUNTER label={} mem_sb={} disk_sb={} raw_bg={} bitmap_free={}",label,v.mem_sb,v.disk_sb,v.raw_bg,v.bitmap_free);v}
struct VisibleSuper{inner:crate::fs::vfs::SuperBlockInner}
impl crate::fs::SuperBlock for VisibleSuper{fn inner(&self)->&crate::fs::vfs::SuperBlockInner{&self.inner}fn get_root_inode(&'static self,_:&str)->Arc<dyn crate::fs::vfs::Inode>{unreachable!()}}
pub fn run(){
 let devices=DEVICE_MANAGER.lock().find_dev_by_major(DeviceMajor::Block); // release manager before I/O
 let mut blocks=alloc::vec::Vec::new();for d in devices{let name=alloc::string::String::from(d.name());#[cfg(target_arch="riscv64")] if let Some(region)=d.mmio_ranges().first(){let address=region.start|<hal::constant::Constant as hal::constant::ConstantsHal>::KERNEL_ADDR_SPACE.start;let status=unsafe{core::ptr::read_volatile((address+0x70)as *const u32)};hal::println!("S4_DIAG_TRANSPORT_STATUS device={} physical={} status={}",name,region.start,status);}if let Some(b)=d.as_blk(){blocks.push((name,b));}}
 hal::println!("S4_DIAG_BEGIN devices={}",blocks.len());
 let mut failed=false;for (name,b) in &blocks{let mut data=[0u8;512];hal::println!("S4_DIAG_READ_BEGIN device={} size={} sector=2 bytes=512",name,b.size());let r=b.diag_read(2,&mut data);hal::println!("S4_DIAG_FIRST_READ device={} size={} sector=2 bytes=512 result={:?}",name,b.size(),r);if r.is_err(){failed=true;break;}}
 if failed{hal::println!("S4_DIAG_DONE first_read_failed=1");shutdown();}
 // Three devices are used only for startup comparison. Two devices isolate sync on a fresh 32MiB image.
 let target=if blocks.len()==2{blocks.iter().find(|(_,b)|b.size()==32*1024*1024).unwrap().1.clone()}else{blocks.iter().find(|(_,b)|b.size()==1024*1024*1024).unwrap().1.clone()};
 hal::println!("S4_DIAG_TARGET size={} device={}",target.size(),blocks.iter().find(|(_,b)|Arc::ptr_eq(b,&target)).unwrap().0);
 let mut owner=Box::new(Disk::new(target.clone()));let mut iface:ext4_blockdev_iface=unsafe{core::mem::zeroed()};let mut cache:ext4_bcache=unsafe{core::mem::zeroed()};let mut buffer=[0u8;512];
 iface.ph_bsize=512;iface.p_user=(&mut *owner as *mut Disk).cast();iface.ph_bbuf=buffer.as_mut_ptr();iface.open=Some(Ext4BlockWrapper::<Disk>::dev_open);iface.close=Some(Ext4BlockWrapper::<Disk>::dev_close);iface.bread=Some(Ext4BlockWrapper::<Disk>::dev_bread);iface.bwrite=Some(Ext4BlockWrapper::<Disk>::dev_bwrite);
 let mut bd:ext4_blockdev=unsafe{core::mem::zeroed()};bd.bdif=&mut iface;bd.bc=&mut cache;
 let m=unsafe{diag_mount(&mut bd)};hal::println!("S4_DIAG_MOUNT result={}",m);if m!=0{hal::println!("S4_DIAG_DONE mount_failed=1");shutdown();}
 if blocks.len()==2{
  let before=view("before-create");let mut file=lwext4_rust::Ext4File::new("diag/new",lwext4_rust::InodeTypes::EXT4_DE_REG_FILE);file.file_open("diag/new",O_CREAT|O_RDWR|O_TRUNC).unwrap();file.file_close().unwrap();let changed=view("after-create");assert_eq!(changed.mem_sb+1,before.mem_sb);
  let sb:Arc<dyn crate::fs::SuperBlock>=Arc::new(VisibleSuper{inner:crate::fs::vfs::SuperBlockInner::new(Some(target.clone()),crate::fs::ext4::Ext4FSType::new("ext4"))});
  let inode=crate::fs::ext4::Ext4Inode::new(Arc::downgrade(&sb),"diag/new",lwext4_rust::InodeTypes::EXT4_DE_REG_FILE);
  use crate::fs::vfs::Inode;let result=inode.sync();hal::println!("S4_DIAG_SYNC real_ext4_inode_sync={:?}",result);assert!(result.is_ok());let synced=view("after-inode-sync");assert_eq!(synced.mem_sb,changed.mem_sb);
  hal::println!("S4_DIAG_SYNC_BOUNDARY sb_matches={} bitmap_group_changed={}",(synced.mem_sb==synced.disk_sb)as u8,(synced.raw_bg==synced.mem_sb)as u8);drop(inode);drop(sb);
 }
 assert_eq!(unsafe{diag_unmount()},0);let mut raw=[0u8;4096];target.diag_read(0,&mut raw).unwrap();let free=u32::from_le_bytes(raw[1040..1044].try_into().unwrap());hal::println!("S4_DIAG_AFTER_UNMOUNT disk_sb={}",free);
 hal::println!("S4_DIAG_DONE mount_ok=1");shutdown();
}
fn shutdown()->!{unsafe{<hal::instruction::Instruction as hal::instruction::InstructionHal>::shutdown(false)}}
