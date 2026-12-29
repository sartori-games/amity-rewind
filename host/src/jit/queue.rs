//! Has code written by a thread of its own while the game goes on: what isn't written yet can be interpreted
//! meanwhile. at_once.rs is the browser's.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use super::{Backend, Care, Code, Job};

/// Functions being written and the ones written, which live as long as this does.
pub struct Queue<T> {
    jobs: Sender<(Job, T)>,
    /// By the order they were asked for.
    written: Receiver<(Option<Code>, T)>,
    waiting: usize,
    dropped: Arc<AtomicBool>,
}

impl<T: Send + 'static> Queue<T> {
    pub fn new() -> Queue<T> {
        let ((jobs, asked), (answers, written)) = (channel::<(Job, T)>(), channel());
        let dropped = Arc::new(AtomicBool::new(false));
        let stop = dropped.clone();
        std::thread::spawn(move || {
            let mut backend = Backend::new(Care::Careful);
            for (job, about) in asked {
                let code = backend.as_mut().and_then(job);
                if stop.load(Ordering::Relaxed) || answers.send((code, about)).is_err() {
                    break;
                }
            }
        });
        Queue { jobs, written, waiting: 0, dropped }
    }

    /// Has a function written. `about` comes back with it.
    pub fn ask(&mut self, about: T, job: Job) {
        if self.jobs.send((job, about)).is_ok() {
            self.waiting += 1;
        }
    }

    /// The next function written, None when this computer has none, and what it was asked for with.
    pub fn take(&mut self) -> Option<(Option<Code>, T)> {
        if self.waiting == 0 {
            return None;
        }
        let written = self.written.try_recv().ok()?;
        self.waiting -= 1;
        Some(written)
    }
}

impl<T> Drop for Queue<T> {
    fn drop(&mut self) { self.dropped.store(true, Ordering::Relaxed); }
}
