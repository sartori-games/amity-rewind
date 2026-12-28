#!/usr/bin/env bash
# Gathers one platform's helper for an Amity game build: the host as `host` (`host.exe` on Windows) and the cores
# next to it, in dist/<platform>-<arch>/ (@amity/game-sdk native-host.ts names that layout), with Vulkan's on a Mac.
#
#   scripts/package.sh <platform>-<arch>        e.g. darwin-arm64, win32-x64
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
target="${1:?usage: package.sh <platform>-<arch>}"
release="${RELEASE_DIR:-$root/host/target/release}"
out="$root/dist/$target"
rm -rf "$out" && mkdir -p "$out"

case "$target" in
  win32-*) cp "$release/rewind-host.exe" "$out/host.exe"; cp "$release"/*_libretro.dll "$out/" ;;
  darwin-*) cp "$release/rewind-host" "$out/host"; cp "$release"/*_libretro.dylib "$out/"; "$root/scripts/moltenvk.sh" "${target#darwin-}" "$out" ;;
  linux-*) cp "$release/rewind-host" "$out/host"; cp "$release"/*_libretro.so "$out/" ;;
  *) echo "unknown target $target" >&2; exit 1 ;;
esac
(cd "$root/dist" && COPYFILE_DISABLE=1 tar -czf "rewind-$target.tar.gz" "$target")
echo "$root/dist/rewind-$target.tar.gz"
