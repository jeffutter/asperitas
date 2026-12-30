#!/usr/bin/env bash
#
# Measure what each part of the resonator callback costs on the board: build `costbench`, flash it,
# capture its console and print the `COST` lines (firmware/src/bin/costbench.rs).
#
#   scripts/cost-bench.sh [out-path]     out-path: the capture artifact, default under firmware/target
#
# FEATURES=drone in the environment also measures the echo, reverb and pad.
#
# Run it in the nix dev shell, on a board with the Daisy bootloader and a debug probe attached. The
# probe only resets the board into the bootloader's DFU window; the image goes over USB. The bench
# starts no audio, so the loopback cable may stay connected. It leaves `costbench` on the board.
#
# Exit codes: 0 figures printed, 1 the build, the flash or the measurement failed.

set -euo pipefail

ROOT=$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"
OUT=${1:-firmware/target/cost-bench.console}

fail() { printf 'cost-bench: %s\n' "$*" >&2; exit 1; }

# The console's device node. The probe has a serial port of its own, so it is found by USB name.
console_node() {
  if [ "$(uname)" = Darwin ]; then
    ioreg -r -n "Asperitas Debug Console" -l | sed -n 's/.*"IOCalloutDevice" = "\(.*\)"/\1/p' | head -n 1
  else
    find /dev/serial/by-id -name '*Asperitas*' 2>/dev/null | head -n 1
  fi
}

FEATURES=${FEATURES:-}
make -C firmware build BINARY=costbench LAYOUT=bootloaded FEATURES="seed3 $FEATURES"
# The resonator's parts, and the drone's four.
expected=9
case " $FEATURES " in *" drone "*) expected=13 ;; esac

log=$(mktemp)
dfu_pid=
cleanup() {
  [ -z "$dfu_pid" ] || kill "$dfu_pid" 2>/dev/null || true
  rm -f "$log"
}
trap cleanup EXIT

# dfu-util waits for the device; the reset opens the bootloader's two-second DFU window.
timeout 30 dfu-util -w -a 0 -s 0x90040000:leave -D firmware/costbench-bootloaded.bin >"$log" 2>&1 &
dfu_pid=$!
sleep 1
(cd firmware && probe-rs reset --chip ASPERITAS_H750IB --chip-description-path asperitas-h750.yaml \
  --non-interactive --connect-under-reset) || fail "probe reset failed"
# dfu-util exits 74 on a successful `:leave`, so its success line is the verdict.
wait "$dfu_pid" || true
dfu_pid=
grep -q "File downloaded successfully" "$log" || { cat "$log" >&2; fail "flash failed"; }

node=
for _ in $(seq 1 100); do
  node=$(console_node)
  [ -n "$node" ] && [ -e "$node" ] && break
  sleep 0.1
done
[ -n "$node" ] && [ -e "$node" ] || fail "the console did not appear"

# The measurement takes a few seconds and the lines repeat every two, so 15 s sees several rounds.
# Records logged before the host attaches may be dropped, hence the allowance. An attach in the
# middle of a frame fails the capture's verdict, so it gets another try.
captured=
for _ in 1 2 3; do
  if cargo run --quiet --release -p asperitas-rig -- capture \
    --device "$node" --duration 15 --out "$OUT" --max-drops 100000; then
    captured=1
    break
  fi
done
[ -n "$captured" ] || fail "capture failed three times"

# One round: the latest line of each part, in the order the bench prints them.
lines=$(grep -a -o 'COST part=[a-z]* blocks=[0-9]* mean_ns=[0-9]* worst_ns=[0-9]*' "$OUT" |
  awk '{ if (!($2 in last)) order[++n] = $2; last[$2] = $0 } END { for (i = 1; i <= n; i++) print last[order[i]] }')
[ "$(printf '%s' "$lines" | grep -c .)" -eq "$expected" ] || fail "expected $expected COST lines, got: ${lines:-none}"
printf '%s\n' "$lines"
printf 'capture: %s\n' "$OUT"
