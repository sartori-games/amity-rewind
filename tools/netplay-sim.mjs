#!/usr/bin/env node
// Plays an online match between N local `rewind-host` processes, standing in for the game windows
// and for the Amity call between them, with simulated latency and loss. Fails on any desync.
//
//   node tools/netplay-sim.mjs --bios <file> --disc <file> [--console ps1] [--players 2] [--seconds 20]
//                              [--latency-ms 40] [--jitter-ms 10] [--loss 0.02] [--input-delay 2] [--host <binary>]
//                              [--web-seats 1 --web <dist/web-ps1/node>] [--min-fps 50] [--machines 0,1,0]
//                              [--kinds portable,portable]
//
// `--machines` puts several players on one computer: for each seat, the lowest seat of the computer that plays it
// (`play`'s `machines`); every seat has its own when it is left out.
//
// `--kinds` is what kind of console everyone runs (`Kind` in host/src/consoles.rs), before and after the restart halfway.
//
// `--web-seats N` puts the browser's build (scripts/build-web.sh) in the last N seats, so a match between
// the desktop's helper and the browser's runs here exactly as it would between a desktop and a browser.
//
// Halfway through, seat 0 sends its machine to everyone and the match restarts from it, the
// path a player joining mid-match or a desync repair takes.

import { spawn } from 'node:child_process'
import { Worker } from 'node:worker_threads'
import { randomBytes } from 'node:crypto'
import { existsSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { parseArgs } from 'node:util'

const TAG_PAD = 1
const TAG_NET = 2
const TAG_STATE = 3
/// How often each fake player changes what it holds, like a person mashing.
const PAD_CHANGE_MS = 50
/// Below this the match is not keeping real time. The average includes the restart halfway,
/// whose resynchronisation (a few round trips) holds every seat for about half a second.
/// `--min-fps` lowers it for a build that is known not to: PS2 on the browser's interpreters.
const DEFAULT_MIN_FPS = 50

const { values: opt } = parseArgs({
  options: {
    console: { type: 'string', default: 'ps1' },
    bios: { type: 'string' },
    disc: { type: 'string' },
    players: { type: 'string', default: '2' },
    machines: { type: 'string' },
    kinds: { type: 'string', default: 'portable,portable' },
    seconds: { type: 'string', default: '20' },
    'latency-ms': { type: 'string', default: '40' },
    'jitter-ms': { type: 'string', default: '10' },
    loss: { type: 'string', default: '0.02' },
    'input-delay': { type: 'string', default: '2' },
    host: { type: 'string', default: resolve(import.meta.dirname, '../host/target/release/rewind-host') },
    'web-seats': { type: 'string', default: '0' },
    // Which end of the table the browser's seats take: `last`, or `first` (seat 0 then owns the card and the restart state).
    'web-at': { type: 'string', default: 'last' },
    web: { type: 'string', default: resolve(import.meta.dirname, '../dist/web-ps1/node') },
    'min-fps': { type: 'string', default: String(DEFAULT_MIN_FPS) },
  },
})
if (!opt.bios || !opt.disc) throw new Error('--bios and --disc are required')
const players = Number(opt.players)
/// For each seat, the lowest seat of the computer that plays it; and those computers, which is what `seat` names below.
const machines = opt.machines ? opt.machines.split(',').map(Number) : Array.from({ length: players }, (_, seat) => seat)
if (machines.length !== players) throw new Error('--machines takes one entry per player')
const [firstKind, restartKind = firstKind] = opt.kinds.split(',')
const computers = [...new Set(machines)]
const seatsOf = (computer) => machines.flatMap((m, seat) => (m === computer ? [seat] : []))
const latency = Number(opt['latency-ms'])
const jitter = Number(opt['jitter-ms'])
const loss = Number(opt.loss)
const webSeats = Number(opt['web-seats'])
const minFps = Number(opt['min-fps'])

function receive(host, data) {
  if (typeof data === 'string') {
    const event = JSON.parse(data)
    if (event.type === 'error') failures.push(`seat ${host.seat}: ${event.message}`)
    if (event.type === 'desync') failures.push(`seat ${host.seat}: desync at frame ${event.frame}`)
    if (event.type === 'stats') stats[host.seat].push(event)
    const waiter = host.waiters.findIndex((w) => w.type === event.type)
    if (waiter >= 0) host.waiters.splice(waiter, 1)[0].done(event)
    else host.events.push(event)
    return
  }
  const bytes = new Uint8Array(data)
  if (bytes[0] === TAG_NET) {
    if (Math.random() < loss) return
    const to = hosts.find((h) => h.seat === bytes[1])
    const relayed = bytes.slice()
    relayed[1] = host.seat
    setTimeout(() => to.socket.readyState === WebSocket.OPEN && to.socket.send(relayed), latency + Math.random() * jitter)
  } else if (bytes[0] === TAG_STATE) {
    // Seat 0's machine, handed to every seat (itself included) as a match restart.
    for (const peer of hosts) peer.socket.send(bytes)
    pendingStates--
  }
}

/// The match is over: an emulator that ends from here on was told to.
let ended = false

function startHost(seat) {
  const token = randomBytes(16).toString('hex')
  const child = spawn(opt.host, ['serve', '--token', token, opt.console], { stdio: ['pipe', 'pipe', 'inherit'] })
  child.once('exit', (code, signal) => {
    if (ended) return
    console.error(`seat ${seat}: its emulator ended mid-match (${signal ?? `code ${code}`})`)
    process.exit(1)
  })
  return new Promise((done, fail) => {
    child.once('error', fail)
    child.stdout.once('data', (chunk) => {
      const { port } = JSON.parse(chunk.toString().split('\n')[0])
      const socket = new WebSocket(`ws://127.0.0.1:${port}/?token=${token}`)
      socket.binaryType = 'arraybuffer'
      const host = { seat, child, socket, events: [], waiters: [] }
      // Listening from the first byte: `hello` can arrive before every other seat is up.
      socket.onmessage = ({ data }) => receive(host, data)
      socket.onopen = () => done(host)
      socket.onerror = () => fail(new Error(`seat ${seat}: no connection`))
    })
  })
}

const isWebSeat = (seat) => (opt['web-at'] === 'first' ? seat < webSeats : seat >= players - webSeats)

/// A browser's peer: the web build in a worker thread (web-peer.mjs), behind a WebSocket's face.
function startWebHost(seat) {
  // build-web.sh names a threaded build's module rewind_host.js (PS2's), any other rewind-host.js.
  const dir = resolve(opt.web)
  const module = pathToFileURL(join(dir, existsSync(join(dir, 'rewind_host.js')) ? 'rewind_host.js' : 'rewind-host.js')).href
  const worker = new Worker(new URL('./web-peer.mjs', import.meta.url), { workerData: { module, console: opt.console } })
  const socket = {
    readyState: WebSocket.OPEN,
    send: (data) => {
      if (typeof data === 'string') worker.postMessage(data)
      else worker.postMessage(new Uint8Array(data).slice().buffer)
    },
  }
  const host = { seat, child: { kill: () => worker.terminate() }, socket, events: [], waiters: [], web: true }
  worker.on('message', (data) => receive(host, data))
  worker.on('error', (e) => failures.push(`seat ${seat}: ${e.message}`))
  return Promise.resolve(host)
}

function send(host, command) {
  host.socket.send(JSON.stringify(command))
}

function nextEvent(host, type) {
  const seen = host.events.findIndex((e) => e.type === type)
  if (seen >= 0) return Promise.resolve(host.events.splice(seen, 1)[0])
  return new Promise((done) => host.waiters.push({ type, done }))
}

// The host's memory card goes to a throwaway folder (store.rs REWIND_DATA_DIR), named for a made-up disc identity.
process.env.REWIND_DATA_DIR = mkdtempSync(join(tmpdir(), 'rewind-sim-'))
const failures = []
const stats = Object.fromEntries(computers.map((seat) => [seat, []]))
let pendingStates = 0
const hosts = await Promise.all(
  computers.map((seat) => (isWebSeat(seat) ? startWebHost(seat) : startHost(seat))),
)

for (const host of hosts) await nextEvent(host, 'hello')
const card = '0'.repeat(64)
for (const host of hosts) {
  send(host, { type: 'boot', bios: opt.bios, disc: opt.disc, players, kind: firstKind, card: host.seat === 0 ? card : null })
}
for (const host of hosts) {
  const booted = await nextEvent(host, 'booted')
  if (host.seat === 0) console.log(`booted: BIOS ${booted.bios}, ${booted.fps.toFixed(3)} fps`)
}

let matchId = 0
function play(kind, fromState) {
  matchId++
  for (const host of hosts) {
    send(host, { type: 'play', matchId, players, local: seatsOf(host.seat), machines, kind, online: true, inputDelay: Number(opt['input-delay']), fromState })
  }
}
play(firstKind, false)

const padTimer = setInterval(() => {
  for (const host of hosts) {
    for (let index = 0; index < seatsOf(host.seat).length; index++) {
      const pad = new Uint8Array([TAG_PAD, index, 0, 0, 0, 0, 0, 0])
      const view = new DataView(pad.buffer)
      view.setUint16(2, 1 << Math.floor(Math.random() * 16), true)
      view.setInt8(4, Math.floor(Math.random() * 256) - 128)
      host.socket.send(pad)
    }
  }
}, PAD_CHANGE_MS)

const seconds = Number(opt.seconds)
await new Promise((done) => setTimeout(done, (seconds * 1000) / 2))
console.log('restarting the match from seat 0\'s machine')
pendingStates = 1
send(hosts[0], { type: 'snapshot' })
while (pendingStates > 0) await new Promise((done) => setTimeout(done, 10))
play(restartKind, true)
await new Promise((done) => setTimeout(done, (seconds * 1000) / 2))

clearInterval(padTimer)
ended = true
for (const host of hosts) send(host, { type: 'stop' })
await Promise.all(hosts.map((host) => nextEvent(host, 'stopped')))
for (const host of hosts) host.child.kill()
rmSync(process.env.REWIND_DATA_DIR, { recursive: true, force: true, maxRetries: 5 })

for (const { seat, web } of hosts) {
  const series = stats[seat]
  const steady = series.slice(2)
  const fps = steady.reduce((sum, s) => sum + s.fps, 0) / Math.max(steady.length, 1)
  const rollback = Math.max(0, ...steady.map((s) => s.rollbackFrames))
  const stalled = steady.reduce((sum, s) => sum + s.stalledFrames, 0)
  const kind = web ? 'web' : 'desktop'
  console.log(`seat ${seat} (${kind}): ${fps.toFixed(1)} fps, rollback up to ${rollback} frames, ${stalled} stalled frames`)
  if (fps < minFps) failures.push(`seat ${seat}: ${fps.toFixed(1)} fps`)
}
if (failures.length > 0) {
  console.error(failures.join('\n'))
  process.exit(1)
}
console.log(`ok: ${players} players on ${computers.length} computers, ${latency}±${jitter} ms, ${loss * 100}% loss, no desync`)
process.exit(0)
