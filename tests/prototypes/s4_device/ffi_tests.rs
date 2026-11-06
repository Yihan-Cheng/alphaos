#![allow(dead_code, unused_variables, non_upper_case_globals, non_camel_case_types, non_snake_case)]
extern crate alloc;
macro_rules! info { ($($t:tt)*) => {}; }
macro_rules! debug { ($($t:tt)*) => {}; }
macro_rules! error { ($($t:tt)*) => {}; }
#[path = "@BINDINGS@"] mod bindings;
#[path = "@BLOCKDEV@"] mod blockdev;
use blockdev::{KernelDevOp,Ext4BlockWrapper};
use bindings::*;
struct Fake { result: Result<usize,i32> }
impl KernelDevOp for Fake {
    type DevType=Self;
    fn read(dev:&mut Self,_:&mut [u8])->Result<usize,i32>{dev.result}
    fn write(dev:&mut Self,_:&[u8])->Result<usize,i32>{dev.result}
    fn seek(_:&mut Self,off:i64,_:i32)->Result<i64,i32>{Ok(off)}
    fn flush(_:&mut Self)->Result<usize,i32>{Ok(0)}
}
#[test]
fn actual_ffi_transfer_counts() {
    let baseline=std::env::var_os("S4_EXPECT_OLD_SHORT_SUCCESS").is_some();
    let mut fake=Fake{result:Ok(512)};
    let mut iface:ext4_blockdev_iface=unsafe{core::mem::zeroed()};
    iface.ph_bsize=512;iface.ph_bcnt=8;iface.p_user=(&mut fake as *mut Fake).cast();
    let mut bd:ext4_blockdev=unsafe{core::mem::zeroed()};bd.bdif=&mut iface;
    let mut buf=[0u8;512];
    let mut cases=0;
    for result in [Ok(512),Ok(511),Ok(0),Ok(513),Err(5)] {
        fake.result=result;
        let expected=if result==Ok(512) || (baseline && result.is_ok()) {0} else {EIO as i32};
        assert_eq!(unsafe{Ext4BlockWrapper::<Fake>::dev_bread(&mut bd,buf.as_mut_ptr().cast(),0,1)},expected);
        assert_eq!(unsafe{Ext4BlockWrapper::<Fake>::dev_bwrite(&mut bd,buf.as_ptr().cast(),0,1)},expected);
        cases+=2;
    }
    println!("S4_FFI_COUNT_CASES={} baseline_old_behavior={}",cases,baseline);
}
