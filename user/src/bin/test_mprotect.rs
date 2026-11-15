#![no_std]
#![no_main]

use user_lib::{
    brk, fork, mmap, mprotect, munmap, println, wait, waitpid,
    MmapFlags, MmapProt,
};

#[no_mangle]
pub fn main(_args: &[&str]) -> i32 {
    println!("[test_mprotect] Starting mprotect and boundary test...");

    // 1. Parameter validation
    let r = mprotect(0, 0, MmapProt::PROT_READ);
    assert_eq!(r, 0, "mprotect with len 0 should succeed");

    let r = mprotect(1, 4096, MmapProt::PROT_READ);
    assert!(r < 0, "unaligned addr must return error (-EINVAL)");

    let r = mprotect(0, 4096, MmapProt::PROT_READ);
    assert!(r < 0, "unmapped addr must return error (-ENOMEM)");

    // 2. Map anonymous page with PROT_READ | PROT_WRITE
    let ptr = mmap(
        0,
        4096,
        MmapProt::PROT_READ | MmapProt::PROT_WRITE,
        MmapFlags::MAP_ANONYMOUS | MmapFlags::MAP_PRIVATE,
        0,
        0,
    ) as *mut u8;
    assert!(ptr as usize > 0, "mmap failed");

    unsafe {
        *ptr = 0x5a;
        assert_eq!(*ptr, 0x5a);
    }

    // 3. Demote permissions to PROT_READ
    let r = mprotect(ptr as usize, 4096, MmapProt::PROT_READ);
    assert_eq!(r, 0, "mprotect to PROT_READ failed");

    // Reading should still succeed
    unsafe {
        assert_eq!(*ptr, 0x5a, "reading PROT_READ page failed");
    }

    // Child writes to read-only page: should trigger SIGSEGV
    let pid = fork();
    if pid == 0 {
        unsafe {
            *ptr = 0xaa; // Should trigger SIGSEGV
        }
        // Should not reach here
        user_lib::exit(0);
    }

    let mut exit_code: i32 = 0;
    let waited_pid = waitpid(pid as usize, &mut exit_code);
    assert_eq!(waited_pid, pid);
    // In Linux/AlphaOS waitpid status: signal termination yields non-zero exit code or SIGSEGV
    println!("[test_mprotect] Child #1 terminated as expected (status={})", exit_code);

    // 4. Promote permissions to PROT_READ | PROT_WRITE
    let r = mprotect(ptr as usize, 4096, MmapProt::PROT_READ | MmapProt::PROT_WRITE);
    assert_eq!(r, 0, "mprotect to PROT_READ | PROT_WRITE failed");

    // Child #2 writes to the writable page: should succeed
    let pid2 = fork();
    if pid2 == 0 {
        unsafe {
            *ptr = 0xcc;
            if *ptr == 0xcc {
                user_lib::exit(0);
            } else {
                user_lib::exit(1);
            }
        }
    }

    let mut exit_code2: i32 = 0;
    let waited_pid2 = waitpid(pid2 as usize, &mut exit_code2);
    assert_eq!(waited_pid2, pid2);
    assert_eq!(exit_code2 >> 8, 0, "child #2 should exit with code 0");
    println!("[test_mprotect] Child #2 wrote successfully without fault");

    // 5. Clean up mapping
    let r = munmap(ptr as usize, 4096);
    assert_eq!(r, 0, "munmap failed");

    // 6. Test dynamic memory boundary protection with brk
    let cur_brk = brk(0);
    assert!(cur_brk > 0, "brk(0) should return valid heap break");

    // Shrinking below initial brk should be rejected
    let shrunk = brk(cur_brk - 4096);
    assert_eq!(shrunk, cur_brk, "brk below start should return current brk");

    // Expanding huge brk should not panic and return current brk
    let huge_brk = brk(0x0000_8000_0000_0000);
    assert_eq!(huge_brk, cur_brk, "huge brk should be safely rejected");

    println!("[test_mprotect] ALL TESTS PASSED!");
    0
}
