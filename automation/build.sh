#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
if [[ "$(rustc --version)" != "rustc 1.98.1 "* ]]; then
  echo "Toolchain differs from verified rustc 1.98.1; review before building." >&2
  exit 2
fi
cargo build --locked --offline --release --target riscv64gc-unknown-none-elf --bin kernel --features kernel
cp target/riscv64gc-unknown-none-elf/release/kernel kernel-rv
