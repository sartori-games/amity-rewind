#!/usr/bin/env bash
# Builds a console's libretro core from its pinned upstream commit plus Rewind's patches.
#
#   scripts/build-core.sh ps1 [out-dir]
#
# The upstream checkout lives in .cache/ (ignored); the core lands in out-dir, next to
# rewind-host (default: host/target/release). Native build for this machine: macOS or Linux.
# Windows builds run on Windows (MSYS2 mingw64) with the same script.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
console="${1:?usage: build-core.sh <console> [out-dir]}"
out="${2:-$root/host/target/release}"

case "$console" in
  ps1)
    repo=https://github.com/libretro/pcsx_rearmed.git
    # Pinned: rollback needs every peer on the same core, byte for byte.
    ref=739260736b4d6ab22921ffd2391762476199c434
    name=pcsx_rearmed
    ;;
  *) echo "unknown console $console" >&2; exit 1 ;;
esac

case "$(uname -s)" in
  Darwin) platform=osx; lib="${name}_libretro.dylib" ;;
  Linux) platform=unix; lib="${name}_libretro.so" ;;
  MINGW*|MSYS*) platform=win64; lib="${name}_libretro.dll" ;;
  *) echo "unsupported host $(uname -s)" >&2; exit 1 ;;
esac

src="$root/.cache/$name"
if [ ! -d "$src/.git" ]; then
  git clone --quiet "$repo" "$src"
fi
git -C "$src" fetch --quiet origin "$ref"
git -C "$src" checkout --quiet --force "$ref"
git -C "$src" clean --quiet -fdx
git -C "$src" submodule --quiet update --init --recursive
for patch in "$root/patches/$name"/*.patch; do
  git -C "$src" apply "$patch"
done

jobs="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)"
make -C "$src" -f Makefile.libretro platform="$platform" -j"$jobs" >/dev/null
mkdir -p "$out"
cp "$src/$lib" "$out/"
echo "$out/$lib"
