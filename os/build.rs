fn main() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    assert!(arch == "riscv64" || arch == "loongarch64", "unsupported kernel architecture");
    let script = format!("src/linker-{arch}-qemu.ld");
    println!("cargo:rerun-if-changed={script}");
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{root}/{script}");
}
