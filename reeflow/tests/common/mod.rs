//! Shared by the tests: a drop counter for closures, and waiting.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Captured by a closure: counts how often the closure was dropped.
pub struct Dropped(pub Arc<AtomicUsize>);

impl Drop for Dropped {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A counter and the guard that bumps it when dropped.
pub fn counter() -> (Arc<AtomicUsize>, Dropped) {
    let n = Arc::new(AtomicUsize::new(0));
    (n.clone(), Dropped(n))
}

/// Polls `f` until it holds or `limit` passes.
pub fn wait_for(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    f()
}

/// Nothing listens on port 1: every dial is refused at once.
pub const REFUSING: &str = "rtsp://127.0.0.1:1/cam";
