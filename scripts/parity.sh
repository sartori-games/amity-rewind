#!/usr/bin/env bash
# Runs the same scripted match on two builds of the helper and reports the first frame whose console RAM differs:
# the test every PS2 core patch passes before it ships. A build is a folder with rewind-host and its cores.
#
#   scripts/parity.sh <build-a> <build-b> --console ps2 --bios <dump> --disc <image> [--frames N] [--players N]
#
# Typical pairs: arm64 vs x86-64 on one Apple silicon Mac (Rosetta runs the x86-64 side; only this test uses it),
# or one platform before vs after a patch. REWIND_PS2_INTERP and the other lab variables reach both sides
# (scripts/build-core.sh with REWIND_LAB=1). Exit status 0: identical; 1: they differ; 2: a run failed.
set -uo pipefail

a="${1:?usage: parity.sh <build-a> <build-b> <trace flags>}"
b="${2:?usage: parity.sh <build-a> <build-b> <trace flags>}"
shift 2
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

for side in a b; do
  dir="${!side}"
  mkdir -p "$work/$side-data"
  REWIND_DATA_DIR="$work/$side-data" "$dir/rewind-host" trace "$@" >"$work/$side.txt" 2>"$work/$side.log" &
done
status=0
wait %1 || status=2
wait %2 || status=2
if [ "$status" -ne 0 ]; then
  echo "a run failed:" >&2
  tail -n 5 "$work/a.log" "$work/b.log" >&2
  exit 2
fi

frames="$(wc -l <"$work/a.txt" | tr -d ' ')"
first="$(cmp "$work/a.txt" "$work/b.txt" 2>/dev/null | sed -n 's/.*line \([0-9]*\).*/\1/p')"
if [ -z "$first" ] && [ "$frames" = "$(wc -l <"$work/b.txt" | tr -d ' ')" ]; then
  echo "identical: $frames frames"
  exit 0
fi
echo "differ: first at frame $(( ${first:-1} - 1 )) of $frames"
exit 1
