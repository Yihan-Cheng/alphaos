fn main() {
    println!("cargo:rerun-if-changed=src/arch/riscv64/linker.ld");
    if std::env::var("TARGET").unwrap() == "riscv64gc-unknown-none-elf" {
        let root = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bin=kernel=-T{root}/src/arch/riscv64/linker.ld");
    }
}
