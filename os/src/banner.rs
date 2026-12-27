// Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
//! AlphaOS boot banner for the early serial console.

use hal::println;

const BANNER: &str = include_str!("ascii_heart.txt");

pub fn print_banner() {
    println!("{}", BANNER);
}
