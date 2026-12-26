#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
arch="${1:-all}"
if [[ "$arch" == all ]]; then
  "$0" riscv64
  "$0" loongarch64
  exit
fi
case "$arch" in
  riscv64) target=riscv64gc-unknown-none-elf; output=kernel-rv ;;
  loongarch64) target=loongarch64-unknown-none; output=kernel-la ;;
  *) echo "usage: $0 [all|riscv64|loongarch64]" >&2; exit 2 ;;
esac
python3 automation/prepare_baseline.py
python3 automation/prepare_native_tools.py
# Pin target settings here; package build.rs chooses an immutable linker script.
export RUSTFLAGS='-Cforce-frame-pointers=no'
if [[ "$arch" == loongarch64 ]]; then
  export RUSTFLAGS="$RUSTFLAGS -Ctarget-feature=-lsx,-lasx"
elif [[ "${ALPHAOS_RV_GENERIC:-0}" != 1 ]]; then
  # Contest QEMU virt advertises Zba/Zbb/Zbs. Use ALPHAOS_RV_GENERIC=1
  # when targeting an older RV64GC CPU without the bit-manipulation ISA.
  export RUSTFLAGS="$RUSTFLAGS -Ctarget-feature=+zba,+zbb,+zbs"
fi
export CARGO_TARGET_DIR="$PROJECT_ROOT/target/baseline"
export IP="${IP:-10.250.225.200}" GATEWAY="${GATEWAY:-10.250.0.1}"
features=net
if [[ "${ALPHAOS_SMP:-0}" == 1 ]]; then features=net,smp; fi
# Keep diagnostics selectable. Default release kernels retain warnings/errors
# and guest stdout, removing per-operation debug logging at compile time.
if [[ -z "${LOG:-}" ]]; then features="$features,contest-log"; fi
ALPHAOS_NATIVE_CC="$(python3 -c 'import json,sys; print(json.load(open(".cache/native/toolchains.json"))[sys.argv[1]]["compiler"])' "$arch")"
export ALPHAOS_NATIVE_CC
cargo build --locked --offline --release --target "$target" -p lwext4_rust
lwext4="$PROJECT_ROOT/third_party/lwext4_rust/c/lwext4"
native="$PROJECT_ROOT/target/native/$arch"
export ALPHAOS_MKFS_EXT="$native/mkfs-ext"
"$ALPHAOS_NATIVE_CC" -Os -static -fno-pie -no-pie -Wl,--gc-sections \
  -I"$lwext4/include" -I"$native/include" -I"$lwext4/blockdev/linux" \
  user/src/mkfs_ext.c "$lwext4/blockdev/linux/file_dev.c" "$native/src/liblwext4.a" \
  -o "$ALPHAOS_MKFS_EXT"
unset ALPHAOS_SCHED_COMPAT ALPHAOS_MUSL_RT
if [[ ${ALPHAOS_USE_MUSL_RT:-1} == 1 ]]; then
  export ALPHAOS_MUSL_RT="$native/alphaos-musl.so"
  bash automation/build_musl.sh "$arch"
elif [[ "$arch" == loongarch64 ]]; then
  export ALPHAOS_SCHED_COMPAT="$native/libalpha_sched.so"
  "$ALPHAOS_NATIVE_CC" -Os -fPIC -shared -nostdlib -Wl,-soname,libalpha_sched.so \
    -Wl,--hash-style=both -o "$ALPHAOS_SCHED_COMPAT" user/src/sched_compat.c
fi
cargo build --locked --offline --release --target "$target" -p user_lib --bin contest_init
export ALPHAOS_CONTEST_INIT="$CARGO_TARGET_DIR/$target/release/contest_init"
cargo build --locked --offline --release --target "$target" -p alphaos-kernel --features "$features"
elf="$CARGO_TARGET_DIR/$target/release/alphaos-kernel"
cp "$elf" "$output.tmp"
mv "$output.tmp" "$output"
ALPHAOS_BUILD_FEATURES="$features" python3 automation/record_build.py "$arch"
