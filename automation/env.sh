#!/usr/bin/env bash
set -euo pipefail
PROJECT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
[ ! -f "$HOME/.cargo/env" ] || source "$HOME/.cargo/env"
cd "$PROJECT_ROOT"
# The competition clone discards dot-directories. Restore Cargo's source config.
if [[ ! -e .cargo/config.toml ]]; then
  mkdir -p .cargo
  ln -sf ../config/cargo-vendor.toml .cargo/config.toml
fi
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-nightly-2025-01-18}"
if [[ "$(rustc --version)" != "rustc 1.86.0-nightly (6067b3631 2025-01-17)" ]]; then
  echo 'Expected nightly-2025-01-18 (rustc 6067b3631); unset RUSTUP_TOOLCHAIN or select the pinned toolchain.' >&2
  exit 2
fi
