#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
suite="${1:-all}"
case "$suite" in
  unit)
    python3 automation/prepare_baseline.py
    cargo test --locked --offline --target "$(rustc -vV | sed -n 's/^host: //p')" -p alphaos --lib --test memory_contract
    ;;
  build) ./automation/build.sh all ;;
  all) "$0" unit; "$0" build ;;
  smoke) ./automation/build.sh "${2:-riscv64}"; python3 automation/smoke.py --arch "${2:-riscv64}" ;;
  basic) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_basic.py --arch "${2:-riscv64}" ;;
  busybox) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_busybox.py --arch "${2:-riscv64}" ;;
  libctest) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_libctest.py --arch "${2:-riscv64}" "${@:3}" ;;
  lua) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_lua.py --arch "${2:-riscv64}" "${@:3}" ;;
  iozone) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_iozone.py --arch "${2:-riscv64}" "${@:3}" ;;
  unixbench) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_unixbench.py --arch "${2:-riscv64}" "${@:3}" ;;
  lmbench) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_lmbench.py --arch "${2:-riscv64}" "${@:3}" ;;
  net) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_net.py --arch "${2:-riscv64}" "${@:3}" ;;
  rt) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_rt.py --arch "${2:-riscv64}" "${@:3}" ;;
  ltp) ./automation/build.sh "${2:-riscv64}"; python3 automation/eval_ltp.py --arch "${2:-riscv64}" "${@:3}" ;;
  official) python3 automation/official.py ;;
  *) echo "usage: $0 [all|unit|build|smoke|basic|busybox|libctest|lua|iozone|unixbench|lmbench|net|rt|ltp|official]" >&2; exit 2 ;;
esac
