//! Where a compiler lives: on the thread that runs its code, and found without asking the system which thread that is,
//! as the core calls thousands of times a frame.

use std::any::Any;
use std::cell::RefCell;
use std::sync::atomic::{AtomicPtr, Ordering};

pub struct Home<T: 'static>(AtomicPtr<T>);

/// Takes a compiler away when its thread ends, and its code with it.
struct Resident<T: 'static> {
    home: &'static Home<T>,
    at: *mut T,
}

thread_local! {
    static RESIDENTS: RefCell<Vec<Box<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

impl<T: 'static> Home<T> {
    pub const fn new() -> Home<T> { Home(AtomicPtr::new(std::ptr::null_mut())) }

    /// The one here, made when there is none.
    ///
    /// # Safety
    /// One caller at a time, always on the same thread until that one ends, and none keeps it.
    pub unsafe fn get<'a>(&'static self, make: impl FnOnce() -> T) -> &'a mut T {
        let mut at = self.0.load(Ordering::Acquire);
        if at.is_null() {
            at = Box::into_raw(Box::new(make()));
            self.0.store(at, Ordering::Release);
            RESIDENTS.with_borrow_mut(|residents| residents.push(Box::new(Resident { home: self, at })));
        }
        // SAFETY: made above, taken away with the thread; the caller's for the rest.
        unsafe { &mut *at }
    }
}

impl<T> Drop for Resident<T> {
    fn drop(&mut self) {
        self.home.0.store(std::ptr::null_mut(), Ordering::Release);
        // SAFETY: made by `get`, and only taken away here.
        drop(unsafe { Box::from_raw(self.at) });
    }
}
