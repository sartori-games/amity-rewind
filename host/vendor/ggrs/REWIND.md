# GGRS 0.13.0, vendored

Copied from crates.io (`ggrs-0.13.0`, MIT OR Apache-2.0) with two changes: the `cfg(target_arch = "wasm32")`
branches in `src/network/protocol.rs` and `src/sessions/p2p_session.rs`, and the `js-sys` dependency in
`Cargo.toml`, now also require `not(target_os = "emscripten")`, and the `instant` imports in `src/network/protocol.rs`,
`src/sessions/p2p_session.rs` and `src/sessions/builder.rs` are `std::time` on emscripten (`instant` 0.1 links
a `_emscripten_get_now` that emscripten doesn't define). Upstream treats every wasm32 target as
wasm-bindgen's; Rewind's web build is emscripten, whose `std` has `SystemTime` and threads. Nothing about
the protocol or the rollback changes, so a web peer and a desktop peer run the same GGRS.
