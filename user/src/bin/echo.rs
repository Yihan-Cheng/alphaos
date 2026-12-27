// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
#![no_std]
#![no_main]
#![feature(str_from_raw_parts)]

use core::str;

#[macro_use]
extern crate user_lib;


#[no_mangle]
pub fn main(args: &[&str]) -> i32 {
    for s in &args[1..] {
        print!("{} ", s);
    }
    print!("\n");
    0
}
