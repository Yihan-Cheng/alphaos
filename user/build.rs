fn main() {
    println!("cargo:rerun-if-env-changed=ALPHAOS_MKFS_EXT");
    println!("cargo:rustc-check-cfg=cfg(embedded_mkfs_ext)");
    if let Some(path) = std::env::var_os("ALPHAOS_MKFS_EXT") {
        let path = std::path::PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-env=ALPHAOS_MKFS_EXT={}", path.display());
        println!("cargo:rustc-cfg=embedded_mkfs_ext");
    }
    println!("cargo:rerun-if-env-changed=ALPHAOS_SCHED_COMPAT");
    println!("cargo:rustc-check-cfg=cfg(embedded_sched_compat)");
    if let Some(path) = std::env::var_os("ALPHAOS_SCHED_COMPAT") {
        let path = std::path::PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-env=ALPHAOS_SCHED_COMPAT={}", path.display());
        println!("cargo:rustc-cfg=embedded_sched_compat");
    }
    println!("cargo:rerun-if-env-changed=ALPHAOS_MUSL_RT");
    println!("cargo:rustc-check-cfg=cfg(embedded_musl_rt)");
    if let Some(path) = std::env::var_os("ALPHAOS_MUSL_RT") {
        let path = std::path::PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        println!("cargo:rustc-env=ALPHAOS_MUSL_RT={}", path.display());
        println!("cargo:rustc-cfg=embedded_musl_rt");
    }
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    println!("cargo:rerun-if-changed=src/linker-{arch}.ld");
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rustc-link-arg=-T{root}/src/linker-{arch}.ld");
}
