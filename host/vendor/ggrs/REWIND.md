# GGRS 0.13.0, vendored

Copied from crates.io (`ggrs-0.13.0`, MIT OR Apache-2.0) with five changes. The first two are the web build's: the `cfg(target_arch = "wasm32")`
branches in `src/network/protocol.rs` and `src/sessions/p2p_session.rs`, and the `js-sys` dependency in
`Cargo.toml`, now also require `not(target_os = "emscripten")`, and the `instant` imports in `src/network/protocol.rs`,
`src/sessions/p2p_session.rs` and `src/sessions/builder.rs` are `std::time` on emscripten (`instant` 0.1 links
a `_emscripten_get_now` that emscripten doesn't define). Upstream treats every wasm32 target as
wasm-bindgen's; Rewind's web build is emscripten, whose `std` has `SystemTime` and threads. Nothing about
the protocol or the rollback changes, so a web peer and a desktop peer run the same GGRS.

The third is how many received inputs `src/network/protocol.rs` keeps (`MIN_RECV_HISTORY_FRAMES`). Upstream keeps
twice the prediction window, which in lockstep is only the newest one: every packet sent before that one's
confirmation made the trip back was dropped, so one packet a round trip got through and a PS2 match at 40 ms each way
ran at 45 fps. It is what a peer remembers, not what it sends: older helpers still play with this one.

The fourth is `src/network/compression.rs`'s decoder. Upstream's (`bitfield-rle`) makes room for whatever length a packet
names, and a failed allocation ends the process: this one reads the same bytes and refuses more than a match's inputs.

The fifth is `P2PSession::last_received_frame`, which says whose input a held frame waits for.
