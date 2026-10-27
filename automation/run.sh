#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
arch="${1:-riscv64}"
./automation/build.sh "$arch"
exec python3 automation/runtime.py run --arch "$arch"
