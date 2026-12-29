//! Writes code while a game plays, for the parts of a PS2 that have to compute the same on every computer: one front
//! end for each (`vu`, `ee`), on top of `Emit`, which is Cranelift's on a computer and wasm in a browser.

#[cfg(not(target_os = "emscripten"))]
mod arena;
#[cfg_attr(target_os = "emscripten", path = "wasm.rs")]
#[cfg_attr(not(target_os = "emscripten"), path = "native.rs")]
mod backend;
#[cfg(test)]
pub mod direct;
pub mod emit;
mod hash;
mod home;
#[cfg_attr(target_os = "emscripten", path = "at_once.rs")]
mod queue;
#[cfg(any(test, feature = "vu-check"))]
pub mod random;

pub use backend::{Backend, Code};
pub use hash::PlaceMap;
pub use home::Home;
pub use queue::Queue;

/// How much time writing a function may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Care {
    /// The game waits for it.
    Quick,
    /// It is written while the game goes on.
    Careful,
}

/// Writes a function for a `Queue`.
pub type Job = Box<dyn FnOnce(&mut Backend) -> Option<Code> + Send>;

/// The function for a key, which written code goes on with by itself (`Emit::go_through`).
#[repr(C, align(32))]
#[derive(Clone, Copy)]
pub struct Slot {
    pub key: u32,
    /// The number to call it with.
    pub number: u32,
    pub code: Option<Code>,
}

impl Slot {
    pub const BYTES: usize = size_of::<Slot>();
}

// Written code reads one as if it had the code: `None` is a null place in it.
const _: () = assert!(size_of::<Option<Code>>() == size_of::<Code>());
