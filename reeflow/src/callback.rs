//! Closures behind C callbacks, and completions as futures.
//!
//! A closure goes to the library as `user`, a pointer to its box, with
//! [`destroy`] as the `destroy` function: the library calls that once,
//! after the last call. A call that fails never calls `destroy`, so the
//! caller takes the box back with [`reclaim`].

use std::ffi::c_void;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

/// `value` as a `user` pointer.
pub(crate) fn into_user<T>(value: T) -> *mut c_void {
    Box::into_raw(Box::new(value)).cast()
}

/// The `destroy` function for a `user` from [`into_user`].
///
/// # Safety
/// `user` comes from `into_user::<T>` and is not used again.
pub(crate) unsafe extern "C" fn destroy<T>(user: *mut c_void) {
    // SAFETY: the caller's promise; the box is dropped once.
    drop(unsafe { Box::from_raw(user.cast::<T>()) });
}

/// Takes back a `user` the library refused (a failed call keeps it).
///
/// # Safety
/// `user` comes from `into_user::<T>` and the library never took it.
pub(crate) unsafe fn reclaim<T>(user: *mut c_void) {
    // SAFETY: the caller's promise.
    unsafe { destroy::<T>(user) }
}

/// The value behind `user` for a call.
///
/// # Safety
/// `user` comes from `into_user::<T>` and lives through the call.
pub(crate) unsafe fn get<'a, T>(user: *mut c_void) -> &'a T {
    // SAFETY: the caller's promise.
    unsafe { &*user.cast::<T>() }
}

/// Runs a host closure; a panic in it gives `fallback` instead of
/// unwinding into the library.
pub(crate) fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

struct State<T> {
    value: Option<T>,
    waker: Option<Waker>,
    /// The library dropped the sender without completing.
    dropped: bool,
}

/// A value the library hands over once, on an engine thread: a future.
///
/// It resolves to `None` only if the library let go without calling back,
/// which it doesn't do for a call that succeeded.
pub struct Completion<T> {
    state: Arc<Mutex<State<T>>>,
}

/// The library's side of a [`Completion`].
pub(crate) struct Sender<T> {
    state: Arc<Mutex<State<T>>>,
    sent: bool,
}

pub(crate) fn completion<T>() -> (Sender<T>, Completion<T>) {
    let state = Arc::new(Mutex::new(State {
        value: None,
        waker: None,
        dropped: false,
    }));
    (
        Sender {
            state: state.clone(),
            sent: false,
        },
        Completion { state },
    )
}

impl<T> Sender<T> {
    pub(crate) fn send(&mut self, value: T) {
        let waker = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            s.value = Some(value);
            s.waker.take()
        };
        self.sent = true;
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        if self.sent {
            return;
        }
        let waker = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            s.dropped = true;
            s.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }
}

impl<T> Future for Completion<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(v) = s.value.take() {
            return Poll::Ready(Some(v));
        }
        if s.dropped {
            return Poll::Ready(None);
        }
        s.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl<T> std::fmt::Debug for Completion<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Completion").finish_non_exhaustive()
    }
}

impl<T> Completion<T> {
    /// Blocks the calling thread until the value comes: for hosts without
    /// an async runtime, never on an engine thread.
    pub fn wait(self) -> Option<T> {
        struct Thread(std::thread::Thread);
        impl std::task::Wake for Thread {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Thread(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut this = self;
        loop {
            if let Poll::Ready(v) = Pin::new(&mut this).poll(&mut cx) {
                return v;
            }
            std::thread::park();
        }
    }
}
