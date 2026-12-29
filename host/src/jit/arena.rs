//! Memory for the computer's own code, in few large pieces: a program is thousands of small functions called in turn,
//! which on pages of their own would push each other out of the processor's caches.

use std::io;

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider};
use cranelift_module::{ModuleError, ModuleResult};
use region::{Allocation, Protection};
use wasmtime_internal_jit_icache_coherence::{clear_cache, pipeline_flush_mt};

const PIECE_BYTES: usize = 4 << 20;
/// A line of the processor's caches: one with code being run isn't written to.
const LINE_BYTES: usize = 64;

struct Piece(Allocation);

// SAFETY: memory like any other, which only its owner gives out.
unsafe impl Send for Piece {}

pub struct Arena {
    /// The last is the one being filled.
    pieces: Vec<Piece>,
    /// Of the last piece, the bytes given out, and those of them ready to run.
    used: usize,
    ready: usize,
}

impl Arena {
    pub fn new() -> Arena { Arena { pieces: Vec::new(), used: 0, ready: 0 } }

    /// The code written since the last time can run, on any thread.
    fn make_ready(&mut self) -> io::Result<()> {
        if let Some(piece) = self.pieces.last() {
            let bytes = self.used - self.ready;
            // SAFETY: within the piece.
            unsafe { clear_cache(piece.0.as_ptr::<u8>().add(self.ready).cast(), bytes) }.map_err(|error| io::Error::other(error.to_string()))?;
            self.ready = self.used;
        }
        Ok(())
    }
}

impl JITMemoryProvider for Arena {
    fn allocate(&mut self, size: usize, align: u64, _kind: JITMemoryKind) -> io::Result<*mut u8> {
        this_thread_writes(true);
        let start = self.used.next_multiple_of(LINE_BYTES.max(align as usize));
        let start = match self.pieces.last() {
            Some(piece) if start + size <= piece.0.len() => start,
            _ => {
                self.make_ready()?;
                self.pieces.push(Piece(region::alloc(size.max(PIECE_BYTES), Protection::READ_WRITE_EXECUTE).map_err(io::Error::other)?));
                self.ready = 0;
                0
            }
        };
        self.used = start + size;
        let piece = self.pieces.last_mut().ok_or(io::ErrorKind::OutOfMemory)?;
        // SAFETY: within the piece.
        Ok(unsafe { piece.0.as_mut_ptr::<u8>().add(start) })
    }

    unsafe fn free_memory(&mut self) { self.pieces.clear(); }

    fn finalize(&mut self, _branch_protection: BranchProtection) -> ModuleResult<()> {
        this_thread_writes(false);
        self.make_ready()
            .and_then(|()| pipeline_flush_mt().map_err(|error| io::Error::other(error.to_string())))
            .map_err(|err| ModuleError::Allocation { err })
    }
}

/// An Apple processor lets a thread write such memory or run it, not both.
fn this_thread_writes(writes: bool) {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn pthread_jit_write_protect_np(enabled: i32);
        }
        // SAFETY: of this thread's memory made to be run only.
        unsafe { pthread_jit_write_protect_np(i32::from(!writes)) };
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let _ = writes;
}
