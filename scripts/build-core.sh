#!/usr/bin/env bash
# Builds a console's libretro core from its pinned upstream commit plus Rewind's patches.
#
#   scripts/build-core.sh ps1 [target] [out-dir]
#
# target: darwin-arm64, darwin-x64 (from a Mac), linux-x64 (on Linux), win32-x64 (MinGW, on Windows or as a
# cross build from a Mac with mingw-w64); default: this machine. The upstream checkout lives in .cache/ (ignored);
# the core lands in out-dir, next to rewind-host (default: host/target/release).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
console="${1:?usage: build-core.sh <console> [target] [out-dir]}"
target="${2:-}"
out="${3:-$root/host/target/release}"

case "$console" in
  ps1)
    repo=https://github.com/libretro/pcsx_rearmed.git
    # Pinned: rollback needs every peer on the same core, byte for byte.
    ref=739260736b4d6ab22921ffd2391762476199c434
    name=pcsx_rearmed
    ;;
  *) echo "unknown console $console" >&2; exit 1 ;;
esac

if [ -z "$target" ]; then
  case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) target=darwin-arm64 ;;
    Darwin-x86_64) target=darwin-x64 ;;
    Linux-x86_64) target=linux-x64 ;;
    MINGW*|MSYS*) target=win32-x64 ;;
    *) echo "unsupported host $(uname -s)-$(uname -m)" >&2; exit 1 ;;
  esac
fi
# The oldest macOS Amity's desktop app runs on.
export MACOSX_DEPLOYMENT_TARGET=11.0
make_args=()
case "$target" in
  darwin-arm64) make_args=(platform=osx "ARCHFLAGS=-arch arm64"); lib="${name}_libretro.dylib" ;;
  # The Makefile detects the architecture from the compiler's first word, which on a Mac is the host's: name it.
  darwin-x64) make_args=(platform=osx ARCH=x86_64 ARCH_DETECTED=x86_64 "CC=clang -arch x86_64" "CXX=clang++ -arch x86_64" "ARCHFLAGS=-arch x86_64"); lib="${name}_libretro.dylib" ;;
  linux-x64) make_args=(platform=unix); lib="${name}_libretro.so" ;;
  win32-x64)
    make_args=(platform=win64)
    if command -v x86_64-w64-mingw32-gcc >/dev/null && [ "$(uname -s)" = Darwin ]; then
      make_args+=(CC=x86_64-w64-mingw32-gcc CXX=x86_64-w64-mingw32-g++ AR=x86_64-w64-mingw32-ar)
    fi
    lib="${name}_libretro.dll" ;;
  *) echo "unknown target $target" >&2; exit 1 ;;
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
make -C "$src" -f Makefile.libretro "${make_args[@]}" -j"$jobs" >/dev/null
mkdir -p "$out"
cp "$src/$lib" "$out/"
echo "$out/$lib"
