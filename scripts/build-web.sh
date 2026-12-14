#!/usr/bin/env bash
# Builds the browser's rewind-host for one console: the core from build-core.sh's `web` target, linked into
# rewind-host compiled for wasm32-unknown-emscripten. Needs emscripten (emcc on PATH) and
# `rustup target add wasm32-unknown-emscripten`.
#
#   scripts/build-web.sh ps1 [out-dir]
#
# out-dir (default dist/web-<console>) gets two builds of the same code:
#   worker/  rewind-host.js + rewind_host.wasm: the ES module a game window's Worker loads (src/web.rs);
#   node/    the same module for Node, reading files from disk: `rewind-host` runs it as the command line
#            (scripts/parity.sh compares the browser's machine with the desktop's), and tools/netplay-sim.mjs
#            seats it in a match as a browser's peer (`--web-seats`), driven as the Worker drives it.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
console="${1:?usage: build-web.sh <console> [out-dir]}"
out="${2:-$root/dist/web-$console}"
case "$console" in
  ps1) core=pcsx_rearmed ;;
  *) echo "no web build for $console yet" >&2; exit 1 ;;
esac

mkdir -p "$out/worker" "$out/node"
archive="$("$root/scripts/build-core.sh" "$console" web "$out")"

# Both builds link the same objects; only how the module starts and reaches files differs.
common=(-sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=1048576 -sMODULARIZE=1 -sEXPORT_ES6=1 -sEXPORT_NAME=createRewindHost
  -sEXPORTED_FUNCTIONS=_main,_rewind_open,_rewind_inbox,_rewind_text,_rewind_binary,_rewind_frame_ms,_rewind_tick,_rewind_flush_card,_rewind_is_open,_rewind_next,_malloc,_free
  -sEXPORTED_RUNTIME_METHODS=FS,ENV,HEAPU8,HEAPU32,callMain)
# The Worker mounts the player's files (WORKERFS) and the saves' folder (IDBFS) itself, so it needs both.
worker=("${common[@]}" -sENVIRONMENT=worker -sINVOKE_RUN=0 -sFORCE_FILESYSTEM=1 -lworkerfs.js -lidbfs.js
  -sEXPORTED_RUNTIME_METHODS=FS,ENV,HEAPU8,HEAPU32,callMain,IDBFS,WORKERFS)
node=("${common[@]}" -sENVIRONMENT=node -sNODERAWFS=1 -sINVOKE_RUN=0 -sEXIT_RUNTIME=1)

build() {
  local name="$1"; shift
  local flags=()
  for flag in "$@"; do flags+=("-C" "link-arg=$flag"); done
  (cd "$root/host" && REWIND_CORE_ARCHIVE="$archive" CARGO_TARGET_DIR="$root/host/target/web-$name" \
    RUSTFLAGS="${flags[*]}" cargo build --quiet --release --target wasm32-unknown-emscripten)
  local built="$root/host/target/web-$name/wasm32-unknown-emscripten/release"
  cp "$built/rewind-host.js" "$built/rewind_host.wasm" "$out/$name/"
}
build worker "${worker[@]}"
build node "${node[@]}"
cat >"$out/node/rewind-host" <<'WRAPPER'
#!/usr/bin/env node
// The browser's rewind-host as a command line: `rewind-host trace ...` as the desktop's binary takes it.
import { dirname, join } from 'node:path'
const { default: createRewindHost } = await import(join(dirname(import.meta.filename), 'rewind-host.js'))
const host = await createRewindHost({ onExit: (code) => process.exit(code) })
process.exitCode = host.callMain(process.argv.slice(2))
WRAPPER
chmod +x "$out/node/rewind-host"
rm "$archive"
echo "$out"
