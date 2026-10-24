#!/usr/bin/env bash
set -euo pipefail
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ ! -f "$HOME/.cargo/env" ] || source "$HOME/.cargo/env"
cd "$PROJECT_ROOT"

export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable}"
