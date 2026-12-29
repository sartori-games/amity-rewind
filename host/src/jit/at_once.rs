//! queue.rs in a browser, whose threads share no code: the thread that asks writes it, at once.

use std::collections::VecDeque;

use super::{Backend, Care, Code, Job};

/// Functions written, which live as long as this does.
pub struct Queue<T> {
    backend: Option<Backend>,
    written: VecDeque<(Option<Code>, T)>,
}

impl<T> Queue<T> {
    pub fn new() -> Queue<T> { Queue { backend: Backend::new(Care::Quick), written: VecDeque::new() } }

    /// Has a function written. `about` comes back with it.
    pub fn ask(&mut self, about: T, job: Job) { self.written.push_back((self.backend.as_mut().and_then(job), about)); }

    /// The next function written, None when the browser has none, and what it was asked for with.
    pub fn take(&mut self) -> Option<(Option<Code>, T)> { self.written.pop_front() }
}
