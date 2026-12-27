#!/usr/bin/env bash
# Runtime sources: musl 1.2.5, https://musl.libc.org/releases/musl-1.2.5.tar.gz (see third_party/musl-COPYRIGHT).
# Build only the ELF interpreter + shared C runtime. No installed sysroot,
# downloaded objects or host headers are used by the guest.
set -euo pipefail
cd "$(dirname "$0")/.."
arch=$1
cc=$(realpath "$ALPHAOS_NATIVE_CC")
out=$ALPHAOS_MUSL_RT
src=third_party/musl-1.2.5.tar.gz
digest=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
echo "$digest  $src" | sha256sum --check --status
# Probe the assembler too. The contest image ships older GCC/binutils
# than the optional developer toolchains.
accept_flags() {
  "$cc" "$@" -x c -c /dev/null -o /dev/null >/dev/null 2>&1
}
options=()
case $arch in
  riscv64)
    # Use the same GCC 13 and recent binutils on both build hosts. The
    # musl cross package in the contest image includes ld 2.37, which
    # cannot link the LP64 multilib. musl builds with -nostdinc/-nostdlib.
    cc=$(command -v riscv64-linux-gnu-gcc)
    isa=rv64gc
    if [[ ${ALPHAOS_RV_GENERIC:-0} != 1 ]] && accept_flags -march=rv64gc_zba_zbb_zbs -mabi=lp64; then
      isa=rv64gc_zba_zbb_zbs
    fi
    flags="-march=$isa -mabi=lp64"
    # The mounted userspace uses the LP64 soft-float ABI. The native
    # toolchain's default libgcc is LP64D. Use the LP64 multilib instead.
    libgcc=$(riscv64-unknown-elf-gcc -march=rv64imac -mabi=lp64 -print-libgcc-file-name)
    test -f "$libgcc"
    options+=("LIBCC=$libgcc")
    ;;
  loongarch64)
    flags='-march=loongarch64 -mabi=lp64d'
    if accept_flags -mno-lsx -mno-lasx; then flags+=' -mno-lsx -mno-lasx'; fi
    ;;
  *) exit 2 ;;
esac
work=$(mktemp -d "$(dirname "$out")/alpha-musl.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
tar -xzf "$src" -C "$work"
patch --batch -s -d "$work/musl-1.2.5" -p1 <third_party/musl-alphaos.patch
mkdir "$work/build"
cd "$work/build"
CC="$cc" CFLAGS="-O3 -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables $flags" \
  "$work/musl-1.2.5/configure" --target="$arch-linux-musl" \
  --disable-static --disable-wrapper --enable-optimize=yes >configure.log || { cat configure.log; exit 1; }
make -s -j6 "${options[@]}" lib/libc.so
"${cc%gcc}strip" --strip-unneeded lib/libc.so -o "$work/libc.so"
# Reject a runtime that would need another shared object to bootstrap.
"${cc%gcc}readelf" --dyn-syms -W "$work/libc.so" | awk '$7=="UND" && $5=="GLOBAL" {print; bad=1} END {exit bad}'
mv "$work/libc.so" "$out"
