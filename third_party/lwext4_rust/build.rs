// Source: lwext4_rust / lwext4, https://github.com/PACTHEMAN123/ext4fs @ 6de4d23b340f. See THIRD_PARTY.md.
// AlphaOS modification of the pinned lwext4_rust build integration.
// Source and retained license declarations: docs/baseline/lwext4-source-lock.json.
use std::{env, fs, path::PathBuf, process::Command};
fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.parent().unwrap().parent().unwrap();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let triple = format!("{arch}-unknown-linux-musl");
    println!("cargo:rerun-if-env-changed=ALPHAOS_NATIVE_CC");
    let cc = env::var_os("ALPHAOS_NATIVE_CC").map(|path| root.join(path))
        .unwrap_or_else(|| root.join(format!(".cache/native/toolchains/{arch}/{triple}/bin/{triple}-gcc")));
    assert!(cc.is_file(), "Run make prepare-native before building lwext4 from source");
    let build = root.join(format!("target/native/{arch}"));
    fs::create_dir_all(&build).unwrap();
    let source = manifest.join("c/lwext4");
    let mut flags = String::from("-std=gnu99 -fPIC -fno-builtin -ffreestanding -ffunction-sections -fdata-sections -g0");
    if arch == "riscv64" { flags.push_str(" -march=rv64gc -mabi=lp64d -mcmodel=medany"); }
    else if arch == "loongarch64" { flags.push_str(" -march=loongarch64 -mabi=lp64d"); }
    else { panic!("unsupported native architecture"); }
    let prefix = cc.file_name().unwrap().to_str().unwrap().strip_suffix("-gcc").expect("cross GCC name");
    let status = Command::new("cmake").arg("-S").arg(&source).arg("-B").arg(&build)
        .arg("-DCMAKE_SYSTEM_NAME=Linux").arg(format!("-DCMAKE_SYSTEM_PROCESSOR={arch}"))
        .arg(format!("-DCMAKE_C_COMPILER={}", cc.display()))
        .arg(format!("-DCMAKE_AR={}", cc.with_file_name(format!("{prefix}-ar")).display()))
        .arg("-DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY")
        .arg("-DCMAKE_BUILD_TYPE=Release").arg("-DLWEXT4_BUILD_SHARED_LIB=OFF")
        .arg("-DLWEXT4_BLOCK_CACHE_SIZE=128")
        .arg("-DVERSION=alphaos-source").arg("-DVERSION_MAJOR=1").arg("-DVERSION_MINOR=0").arg("-DVERSION_PATCH=0")
        .arg(format!("-DCMAKE_C_FLAGS={flags}"))
        .status().expect("execute cmake");
    assert!(status.success(), "native CMake configure failed");
    assert!(Command::new("cmake").arg("--build").arg(&build).args(["--target", "lwext4", "--parallel", "4"])
        .status().expect("compile lwext4").success(), "native C compile failed");
    assert!(build.join("src/liblwext4.a").is_file());
    println!("cargo:rustc-link-lib=static=lwext4");
    println!("cargo:rustc-link-search=native={}", build.join("src").display());
    println!("cargo:rerun-if-changed=c");
    println!("cargo:rerun-if-changed={}", build.join("src/liblwext4.a").display());
    println!("cargo:rerun-if-changed={}", cc.display());
}
