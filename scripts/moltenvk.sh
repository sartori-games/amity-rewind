#!/usr/bin/env bash
# Puts MoltenVK (Vulkan over Metal, Apache 2.0) in a Mac's package: the PS2 core draws on the GPU through it. Khronos'
# own build, checked by its hash, cut to the one instruction set the package is for. The names are lowercase because
# the desktop app takes no others.
#
#   scripts/moltenvk.sh <arm64|x64> <folder>
set -euo pipefail

version=v1.4.2
sha256=f95765a6229cb7b915990a2890ce12ebe36a730b021545d3d52ae69ce4c4024e
arch="${1:?usage: moltenvk.sh <arm64|x64> <folder>}" out="${2:?usage: moltenvk.sh <arm64|x64> <folder>}"
[ "$arch" = x64 ] && arch=x86_64

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl -fsSL --retry 3 -o "$work/moltenvk.tar" "https://github.com/KhronosGroup/MoltenVK/releases/download/$version/MoltenVK-macos.tar"
echo "$sha256  $work/moltenvk.tar" | shasum -a 256 -c - >/dev/null
tar -xf "$work/moltenvk.tar" -C "$work" MoltenVK/LICENSE MoltenVK/MoltenVK/dynamic/dylib/macOS/libMoltenVK.dylib
lipo "$work/MoltenVK/MoltenVK/dynamic/dylib/macOS/libMoltenVK.dylib" -thin "$arch" -output "$out/libmoltenvk.dylib"
# Apple silicon runs no unsigned code, and cutting the file broke its signature.
codesign --force --sign - "$out/libmoltenvk.dylib"
cp "$work/MoltenVK/LICENSE" "$out/moltenvk-license.txt"
