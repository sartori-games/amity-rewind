#!/usr/bin/env bash
# Builds the browser's rewind-host for one console: the core from build-core.sh's `web` target, linked into
# rewind-host compiled for wasm32-unknown-emscripten. Needs emscripten (emcc on PATH) and
# `rustup target add wasm32-unknown-emscripten`; PS2 also needs a nightly toolchain with rust-src
# (`rustup component add rust-src --toolchain nightly`).
#
#   scripts/build-web.sh ps1|ps2 [out-dir]
#
# PS2's core runs its EE and its GS on threads of their own, so its build is a threaded one: wasm
# threads (SharedArrayBuffer, a cross-origin isolated page) and a standard library rebuilt with atomics.
#
# out-dir (default dist/web-<console>) gets two builds of the same code:
#   worker/  <module> + rewind_host.wasm: the ES module a game window's Worker loads (src/web.rs);
#   node/    the same module for Node, reading files from disk: `rewind-host` runs it as the command line
#            (scripts/parity.sh compares the browser's machine with the desktop's), and tools/netplay-sim.mjs
#            seats it in a match as a browser's peer (`--web-seats`), driven as the Worker drives it.
# The module is rewind-host.js, or rewind_host.js for a threaded build: its threads load the module again
# by the name emcc gave it, which is the crate's with an underscore.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
console="${1:?usage: build-web.sh <console> [out-dir]}"
out="${2:-$root/dist/web-$console}"
# threaded: the console's extra link flags; cargo_args and rustflags how rust-std is built for them. PS1 leaves
# the first two empty, so they expand as ${a[@]+"${a[@]}"}: macOS's bash 3.2 calls an empty array unbound under `set -u`.
threaded=()
module=rewind-host.js
toolchain=()
cargo_args=()
# Every browser that can open the window has them (Safari since 16.4), and states are hashed with them.
rustflags=(-C target-feature=+simd128)
case "$console" in
  ps1) ;;
  ps2)
    # The pool is made before the module runs: a thread the core starts while its caller waits must
    # not wait for a Worker to load. LRPS2 runs the EE, VU1 and up to four rasterizers in it; 8 has room.
    # 256 MB to start: the EE's 32 MB, the IOP's, the VUs', the GS's 4 MB VRAM and its software renderer's
    # buffers are all made at load. setjmp/longjmp as wasm exceptions: the interpreter leaves a block by one.
    threaded=(-pthread -sPTHREAD_POOL_SIZE=8 -sMAXIMUM_MEMORY=4GB -sINITIAL_MEMORY=256MB -sSUPPORT_LONGJMP=wasm -lc++ -lc++abi)
    module=rewind_host.js
    toolchain=(+nightly)
    cargo_args=(-Z build-std=std,panic_unwind)
    rustflags+=(-C target-feature=+atomics,+bulk-memory,+mutable-globals)
    ;;
  *) echo "unknown console $console" >&2; exit 1 ;;
esac

mkdir -p "$out/worker" "$out/node"
archive="$("$root/scripts/build-core.sh" "$console" web "$out")"

# Both builds link the same objects; only how the module starts and reaches files differs.
common=(${threaded[@]+"${threaded[@]}"} -sALLOW_MEMORY_GROWTH=1 -sSTACK_SIZE=1048576 -sMODULARIZE=1 -sEXPORT_ES6=1 -sEXPORT_NAME=createRewindHost
  -sEXPORTED_FUNCTIONS=_main,_rewind_open,_rewind_inbox,_rewind_text,_rewind_binary,_rewind_frame_ms,_rewind_tick,_rewind_flush_card,_rewind_is_open,_rewind_next,_malloc,_free
  -sEXPORTED_RUNTIME_METHODS=FS,ENV,HEAPU8,HEAPU32,callMain)
# The Worker mounts the player's files (WORKERFS) and the saves' folder (IDBFS) itself, so it needs both.
worker=("${common[@]}" -sENVIRONMENT=worker -sINVOKE_RUN=0 -sFORCE_FILESYSTEM=1 -lworkerfs.js -lidbfs.js
  -sEXPORTED_RUNTIME_METHODS=FS,ENV,HEAPU8,HEAPU32,callMain,IDBFS,WORKERFS)
# No EXIT_RUNTIME: with it the runtime ends the first time Node's event loop runs a callback for the module
# with nothing keeping it alive, which in PS2's threaded build is the first message from a core thread once
# a driver (tools/web-peer.mjs) returns between frames. That stops every thread, and each tick after waits
# out the GS's one-second wedge. The command line exits itself instead.
node=("${common[@]}" -sENVIRONMENT=node -sNODERAWFS=1 -sINVOKE_RUN=0)

build() {
  local name="$1"; shift
  local flags=(${rustflags[@]+"${rustflags[@]}"})
  for flag in "$@"; do flags+=("-C" "link-arg=$flag"); done
  local target_dir="$root/host/target/web-$console-$name"
  (cd "$root/host" && REWIND_CORE_ARCHIVE="$archive" CARGO_TARGET_DIR="$target_dir" \
    RUSTFLAGS="${flags[*]}" cargo ${toolchain[@]+"${toolchain[@]}"} build --quiet --release --target wasm32-unknown-emscripten ${cargo_args[@]+"${cargo_args[@]}"})
  local built="$target_dir/wasm32-unknown-emscripten/release"
  cp "$built/rewind-host.js" "$out/$name/$module"
  cp "$built/rewind_host.wasm" "$out/$name/"
}
build worker "${worker[@]}"
build node "${node[@]}"
cat >"$out/node/rewind-host" <<WRAPPER
#!/usr/bin/env node
// The browser's rewind-host as a command line: \`rewind-host trace ...\` as the desktop's binary takes it.
const { default: createRewindHost } = await import(new URL('$module', import.meta.url).href)
const host = await createRewindHost()
// main's status, or the one it gave exit(); the core's threads would keep Node running otherwise.
process.exit(host.callMain(process.argv.slice(2)))
WRAPPER
chmod +x "$out/node/rewind-host"
rm "$archive"
echo "$out"
