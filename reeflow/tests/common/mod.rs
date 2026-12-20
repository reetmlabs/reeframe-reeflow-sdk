//! Shared by the tests: a drop counter for closures, waiting, and the test
//! clip.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use reeflow::{ClipFrame, Codec, mp4_write_clip};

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

/// 50 frames of 320x180 H.264 at 25 fps, a keyframe every 25 (see
/// `data/ORIGIN.txt`).
const BARS: &[u8] = include_bytes!("../data/bars-320x180.h264");

/// The clip as a tap gives it: one Annex B access unit per picture, the
/// parameter sets in front of each keyframe.
pub fn access_units() -> Vec<(Vec<u8>, bool)> {
    let mut nals = Vec::new();
    let mut i = 0;
    while let Some(p) = BARS[i..].windows(3).position(|w| w == [0, 0, 1]) {
        let start = i + p + 3;
        let end = BARS[start..]
            .windows(3)
            .position(|w| w == [0, 0, 1])
            .map_or(BARS.len(), |q| start + q);
        let mut nal = &BARS[start..end];
        while nal.last() == Some(&0) {
            nal = &nal[..nal.len() - 1];
        }
        nals.push(nal);
        i = end;
    }
    let mut pending = Vec::new();
    let mut units: Vec<(Vec<u8>, bool)> = Vec::new();
    for nal in nals {
        let t = nal[0] & 0x1F;
        let mut au = vec![0, 0, 0, 1];
        au.extend_from_slice(nal);
        match t {
            7 | 8 => pending.extend_from_slice(&au),
            1 | 5 => {
                if nal[1] & 0x80 != 0 || units.is_empty() {
                    units.push((std::mem::take(&mut pending), t == 5));
                }
                units.last_mut().unwrap().0.extend_from_slice(&au);
            }
            _ => {}
        }
    }
    units
}

/// Writes the clip as an MP4 at `path`.
pub fn write_bars(path: &Path) {
    let units = access_units();
    let frames: Vec<ClipFrame<'_>> = units
        .iter()
        .enumerate()
        .map(|(n, (data, keyframe))| ClipFrame {
            data,
            pts_us: n as i64 * 40_000,
            keyframe: *keyframe,
        })
        .collect();
    let info = mp4_write_clip(path, Codec::H264, &frames).unwrap();
    assert_eq!(info.frames, 50);
    assert_eq!(info.duration, Duration::from_secs(2));
}
