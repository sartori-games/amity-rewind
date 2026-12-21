#!/usr/bin/env bash
# Builds and packages the helper for every desktop platform from one Mac: both macOS architectures natively,
# Windows with mingw-w64 (brew install mingw-w64), Linux in Docker on Debian 12 (glibc 2.36).
# Out: dist/rewind-<target>.tar.gz and dist/SHA256SUMS. CI (.github/workflows/build.yml) does the same per runner.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
export MACOSX_DEPLOYMENT_TARGET=11.0
manifest=host/Cargo.toml

for t in darwin-arm64:aarch64-apple-darwin darwin-x64:x86_64-apple-darwin win32-x64:x86_64-pc-windows-gnu; do
  target="${t%%:*}" triple="${t#*:}"
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    cargo build --release --quiet --manifest-path "$manifest" --target "$triple"
  stage="host/target/$triple/release"
  scripts/build-core.sh ps1 "$target" "$stage" >/dev/null
  scripts/build-core.sh ps2 "$target" "$stage" >/dev/null
  RELEASE_DIR="$stage" scripts/package.sh "$target"
done

# In a git worktree, .git names the main repository's directory by its absolute path: mount it there too, or git
# fails inside the container (a plain clone's is already under /src; the second mount is harmless).
git_dir="$(git rev-parse --path-format=absolute --git-common-dir)"
docker run --rm --platform linux/amd64 -v "$root":/src -v "$git_dir":"$git_dir":ro -w /src rust:1-bookworm bash -c '
  set -e; git config --global --add safe.directory "*"
  apt-get update -qq && apt-get install -y -qq libasound2-dev cmake >/dev/null
  CARGO_TARGET_DIR=/src/host/target/linux cargo build --release --quiet --manifest-path host/Cargo.toml
  scripts/build-core.sh ps1 linux-x64 /src/host/target/linux/release >/dev/null
  scripts/build-core.sh ps2 linux-x64 /src/host/target/linux/release >/dev/null
  RELEASE_DIR=/src/host/target/linux/release scripts/package.sh linux-x64'

(cd dist && shasum -a 256 rewind-*.tar.gz > SHA256SUMS && cat SHA256SUMS)
