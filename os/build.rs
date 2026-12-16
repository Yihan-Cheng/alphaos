fn main() {
    println!("cargo:rerun-if-env-changed=ALPHAOS_CONTEST_INIT");
    println!("cargo:rustc-check-cfg=cfg(embedded_contest_init)");
    if let Some(path) = std::env::var_os("ALPHAOS_CONTEST_INIT") {
        let path = std::path::PathBuf::from(path);
        assert!(path.is_file(), "missing contest init: {}", path.display());
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-cfg=embedded_contest_init");
        println!("cargo:rustc-env=ALPHAOS_CONTEST_INIT={}", path.display());
    }
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    assert!(arch == "riscv64" || arch == "loongarch64", "unsupported kernel architecture");
    let script = format!("src/linker-{arch}-qemu.ld");
    println!("cargo:rerun-if-changed={script}");
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=--wrap=memcpy");
    println!("cargo:rustc-link-arg=--wrap=memset");
    println!("cargo:rustc-link-arg=-T{root}/{script}");
}
