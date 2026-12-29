#!/usr/bin/env bash
# Builds a console's libretro core from its pinned upstream commit plus Rewind's patches.
#
#   scripts/build-core.sh ps1|ps2 [target] [out-dir]
#
# target: darwin-arm64, darwin-x64 (from a Mac), linux-x64 (on Linux), win32-x64 (MinGW, on Windows or as a
# cross build from a Mac or Linux with mingw-w64), web (emscripten: a static archive scripts/build-web.sh links into
# the browser's rewind-host); default: this machine. The upstream checkout lives in .cache/ (ignored);
# the core lands in out-dir, next to rewind-host (default: host/target/release).
# REWIND_LAB=1 builds the PS2 core with the determinism lab's probes (patches/ps2/0005); never ship one.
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
  ps2)
    repo=https://github.com/libretro/ps2.git
    ref=fd8a710acebaae16fa91984cfa7e4fd878fa0db8
    name=ps2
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
# Set when Windows is built from another system, with mingw-w64's prefixed compilers.
mingw_cross=""
case "$target:$(uname -s)" in win32-x64:Darwin|win32-x64:Linux) mingw_cross=1 ;; esac
# The oldest macOS Amity's desktop app runs on.
export MACOSX_DEPLOYMENT_TARGET=11.0
if [ "$console" = ps2 ]; then
  # LRPS2 builds with CMake. Two renderers are compiled in: the software one, which every online machine
  # runs, and Vulkan's for a solo one (consoles.rs; on a Mac it needs libmoltenvk.dylib next to rewind-host, scripts/moltenvk.sh).
  # No fused multiply-add the source didn't write: the GS and IPU are built once per x86 ISA tier, a peer
  # runs the tier its CPU has, and a contracted FMA would round differently from the plain tier.
  cflags="-ffp-contract=off${REWIND_LAB:+ -DREWIND_LAB}"
  cmake_args=(-DCMAKE_BUILD_TYPE=Release -DLIBRETRO=ON -DUSE_VULKAN=ON -DUSE_OPENGL=OFF
    "-DCMAKE_C_FLAGS=$cflags" "-DCMAKE_CXX_FLAGS=$cflags")
  # LTO over the emulator's own sources on Apple (upstream's subset; patches/ps2/0016 makes it link on arm64):
  # 3 % fewer instructions on the interpreter every online machine runs and 8 % fewer on the recompilers, GTA LCS
  # gameplay on an M5, the machine itself identical. Not with GCC: it reads the GS format table through a C and a
  # C++ type (GSState.c, GSLocalMemory.h) and warns its LTO may misoptimize that, untestable from a Mac.
  case "$target" in darwin-*) cmake_args+=(-DLTO_PCSX2_CORE=ON) ;; esac
  case "$target" in
    darwin-arm64) cmake_args+=(-DCMAKE_OSX_ARCHITECTURES=arm64); lib=pcsx2_libretro.dylib ;;
    darwin-x64) cmake_args+=(-DCMAKE_OSX_ARCHITECTURES=x86_64); lib=pcsx2_libretro.dylib ;;
    linux-x64) lib=pcsx2_libretro.so ;;
    # The interpreters and the C rasterizer only, SIMD through emscripten's SSE headers, threads on
    # (patches/ps2/0011): a static archive build-web.sh links into the browser's rewind-host.
    web) cmake_args+=(-DUSE_VULKAN=OFF); lib=pcsx2_libretro.a ;;
    win32-x64)
      lib=pcsx2_libretro.dll
      if [ -n "$mingw_cross" ]; then
        cmake_args+=(-DCMAKE_SYSTEM_NAME=Windows -DCMAKE_SYSTEM_PROCESSOR=x86_64
          -DCMAKE_C_COMPILER=x86_64-w64-mingw32-gcc -DCMAKE_CXX_COMPILER=x86_64-w64-mingw32-g++
          -DCMAKE_RC_COMPILER=x86_64-w64-mingw32-windres)
      fi
      # MinGW's runtimes (libgcc, libstdc++, winpthread) linked in: a player's Windows has none of them.
      cmake_args+=(-DCMAKE_SHARED_LINKER_FLAGS=-static) ;;
    *) echo "unknown target $target" >&2; exit 1 ;;
  esac
fi
make_args=()
case "$console:$target" in
  ps2:*) ;;
  *:darwin-arm64) make_args=(platform=osx "ARCHFLAGS=-arch arm64"); lib="${name}_libretro.dylib" ;;
  # The Makefile detects the architecture from the compiler's first word, which on a Mac is the host's: name it.
  *:darwin-x64) make_args=(platform=osx ARCH=x86_64 ARCH_DETECTED=x86_64 "CC=clang -arch x86_64" "CXX=clang++ -arch x86_64" "ARCHFLAGS=-arch x86_64"); lib="${name}_libretro.dylib" ;;
  *:linux-x64) make_args=(platform=unix); lib="${name}_libretro.so" ;;
  # The same source and patches as the desktop's core, as wasm objects: no dynarec (the options pin the
  # interpreter everywhere anyway) and no threads, so the browser's machine is the desktop's, byte for byte.
  # -O3 as the desktop's clang build gets, and LTO, which lets the link inline the interpreter's per-branch
  # event test into its loop (the Makefile's emscripten default is -O2): about 10 % off a browser's frame.
  *:web) make_args=(platform=emscripten "CFLAGS_OPT=-O3 -flto"); lib="${name}_libretro_emscripten.bc" ;;
  *:win32-x64)
    make_args=(platform=win64)
    if [ -n "$mingw_cross" ]; then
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
mkdir -p "$out"
if [ "$console" = ps2 ]; then
  build="$src/build-$target"
  configure=(cmake)
  [ "$target" = web ] && configure=(emcmake cmake)
  "${configure[@]}" -S "$src" -B "$build" "${cmake_args[@]}" >/dev/null
  cmake --build "$build" -j"$jobs" >/dev/null
  # The library lands in libretro/ on Apple and Windows builds, in bin/ on Linux.
  cp "$(find "$build" -name "$lib" -type f | head -n 1)" "$out/"
else
  if [ "$target" = web ]; then
    emmake make -C "$src" -f Makefile.libretro "${make_args[@]}" -j"$jobs" >/dev/null
    # The Makefile names the archive .bc, which emcc would take for one bitcode file.
    cp "$src/$lib" "$out/${name}_libretro.a"
    lib="${name}_libretro.a"
  else
    make -C "$src" -f Makefile.libretro "${make_args[@]}" -j"$jobs" >/dev/null
    cp "$src/$lib" "$out/"
  fi
fi
echo "$out/$lib"
