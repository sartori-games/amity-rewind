// A browser's peer for tools/netplay-sim.mjs: the web build of rewind-host (scripts/build-web.sh, its node/
// module) in a worker thread, driven the way a game window's Worker drives it
// (amity-games: packages/rewind/src/host/worker.ts): messages in through the inbox, one `rewind_tick` per
// frame on the Worker's own clock, and everything `rewind_next` hands out posted back. To the simulator it
// looks like a WebSocket to a desktop helper.

import { mkdtempSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { parentPort, workerData } from 'node:worker_threads'

const KIND_TEXT = 0
/// Wait between checks while nothing plays.
const IDLE_MS = 5
/// A frame held for a peer is tried again this soon (the desktop's STALL_RETRY).
const STALL_RETRY_MS = 1
/// Falling further behind than this many frames resets the clock instead of racing to catch up.
const MAX_LAG_FRAMES = 3

const { default: createRewindHost } = await import(workerData.module)
// The memory card's folder, as the desktop's helper reads it from its environment (store.rs), and a
// scratch folder of this peer's own: in Node every peer's module sees the same disk.
const host = await createRewindHost({
  noInitialRun: true,
  preRun: [
    (module) =>
      Object.assign(module.ENV, {
        REWIND_DATA_DIR: process.env.REWIND_DATA_DIR ?? '',
        TMPDIR: mkdtempSync(join(tmpdir(), 'rewind-web-peer-')),
      }),
  ],
})
const encoder = new TextEncoder()
const decoder = new TextDecoder()
const lengthOut = host._malloc(4)

function inbox(bytes) {
  const at = host._rewind_inbox(bytes.length)
  host.HEAPU8.set(bytes, at)
}

function pump() {
  for (;;) {
    const at = host._rewind_next(lengthOut)
    if (at === 0) return
    const length = host.HEAPU32[lengthOut >>> 2]
    const message = host.HEAPU8.slice(at, at + length)
    if (message[0] === KIND_TEXT) parentPort.postMessage(decoder.decode(message.subarray(1)))
    else {
      const body = message.slice(1).buffer
      parentPort.postMessage(body, [body])
    }
  }
}

parentPort.on('message', (data) => {
  if (typeof data === 'string') {
    inbox(encoder.encode(data))
    host._rewind_text()
  } else {
    inbox(new Uint8Array(data))
    host._rewind_binary()
  }
  pump()
})

inbox(encoder.encode(workerData.console))
if (!host._rewind_open()) throw new Error(`this build has no ${workerData.console}`)
pump()

let deadline = performance.now()
function frame() {
  const frameMs = host._rewind_frame_ms()
  if (frameMs === 0) {
    deadline = performance.now()
    setTimeout(frame, IDLE_MS)
    return
  }
  const ran = host._rewind_tick()
  pump()
  if (!host._rewind_is_open()) return
  if (!ran) {
    setTimeout(frame, STALL_RETRY_MS)
    return
  }
  const now = performance.now()
  deadline += frameMs
  if (now > deadline + frameMs * MAX_LAG_FRAMES) deadline = now
  setTimeout(frame, Math.max(0, deadline - now))
}
frame()
