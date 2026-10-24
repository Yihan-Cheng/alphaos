#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
./automation/build.sh
exec "${KERNEL_QEMU_RV:-qemu-system-riscv64}" -machine virt -m 128M -smp 1 -nographic -monitor none -bios default -kernel target/riscv64gc-unknown-none-elf/release/kernel
