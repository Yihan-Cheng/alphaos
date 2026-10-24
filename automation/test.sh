#!/usr/bin/env bash
source "$(dirname "$0")/env.sh"
suite="${1:-all}"
case "$suite" in
  unit) cargo test --locked --offline --lib --test memory_contract ;;
  smoke) ./automation/build.sh; python3 automation/smoke.py ;;
  all) "$0" unit; "$0" smoke ;;
  official) python3 automation/official.py ;;
  *) echo "usage: $0 [all|unit|smoke|official]" >&2; exit 2 ;;
esac
