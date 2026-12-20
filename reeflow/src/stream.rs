//! Streams, and what uses them: holds, taps, feeds and snapshots.

use std::ffi::{CString, c_char, c_void};
use std::ptr;
use std::time::Duration;

use reeflow_sys as sys;

use crate::callback::{Completion, Sender, completion, destroy, get, guard, into_user, reclaim};
use crate::engine::Engine;
use crate::{Result, borrowed, check, cstring};

/// A stream the host opened: a camera's sources, tried in order, dialed
/// only while something uses it. Dropping it closes it and ends what uses
/// it.
pub struct Stream {
    pub(crate) raw: *mut sys::rf_stream,
}

// SAFETY: the C interface may be called from any thread at once.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}

impl Stream {
    /// Opens a stream on `sources`. With a `name` it can be served by that
    /// name over RTSP (a name already open is [`crate::ErrorKind::Busy`]).
    pub fn open(engine: &Engine, name: Option<&str>, sources: &[&str]) -> Result<Self> {
        let name = name.map(cstring).transpose()?;
        let sources: Vec<CString> = sources.iter().map(|s| cstring(s)).collect::<Result<_>>()?;
        let ptrs: Vec<*const c_char> = sources.iter().map(|s| s.as_ptr()).collect();
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; the strings live through the call.
        check(unsafe {
            sys::rf_stream_open(
                engine.raw,
                name.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
                ptrs.as_ptr(),
                ptrs.len(),
                &mut raw,
            )
        })?;
        Ok(Self { raw })
    }

    /// Uses `source` from the next dial on; [`Stream::restart`] uses it now.
    pub fn set_source(&self, source: &str) -> Result<()> {
        let source = cstring(source)?;
        // SAFETY: a live handle and a C string.
        check(unsafe { sys::rf_stream_set_source(self.raw, source.as_ptr()) })
    }

    /// Ends the running connection and dials again at once; returns how
    /// many connections were running.
    pub fn restart(&self) -> Result<u32> {
        let mut n = 0;
        // SAFETY: a live handle; `n` is writable.
        check(unsafe { sys::rf_stream_restart(self.raw, &mut n) })?;
        Ok(n)
    }

    /// Sets how the stream redials, from its next connection end or failed
    /// dial on.
    pub fn set_reconnect(&self, reconnect: Reconnect) -> Result<()> {
        let raw = sys::rf_reconnect {
            size: size_of::<sys::rf_reconnect>() as u32,
            stable_after_ms: millis(reconnect.stable_after),
            circuit_failures: reconnect.circuit_failures.unwrap_or(sys::RF_CIRCUIT_NEVER),
            circuit_open_for_ms: millis(reconnect.circuit_open_for),
            max_delay_after_stable_ms: millis(reconnect.max_delay_after_stable),
        };
        // SAFETY: a live handle and a sized struct.
        check(unsafe { sys::rf_stream_set_reconnect(self.raw, &raw) })
    }

    /// How the stream redials now.
    pub fn reconnect(&self) -> Result<Reconnect> {
        let mut raw = sys::rf_reconnect {
            size: size_of::<sys::rf_reconnect>() as u32,
            stable_after_ms: 0,
            circuit_failures: 0,
            circuit_open_for_ms: 0,
            max_delay_after_stable_ms: 0,
        };
        // SAFETY: a live handle and a sized struct to write.
        check(unsafe { sys::rf_stream_get_reconnect(self.raw, &mut raw) })?;
        Ok(Reconnect {
            stable_after: Duration::from_millis(raw.stable_after_ms.into()),
            circuit_failures: (raw.circuit_failures != sys::RF_CIRCUIT_NEVER)
                .then_some(raw.circuit_failures),
            circuit_open_for: Duration::from_millis(raw.circuit_open_for_ms.into()),
            max_delay_after_stable: Duration::from_millis(raw.max_delay_after_stable_ms.into()),
        })
    }

    /// Keeps the stream connected and reports each change of state, from
    /// [`HoldState::Connecting`]. Live video that stops for `stall`
    /// (zero: 10 s) reports [`HoldState::Down`].
    pub fn hold<F>(&self, stall: Duration, on_state: F) -> Result<Hold>
    where
        F: Fn(HoldState) + Send + Sync + 'static,
    {
        let user = into_user(on_state);
        let mut raw = ptr::null_mut();
        // SAFETY: a live handle; `user` is an `F` that `destroy::<F>` frees.
        let r = check(unsafe {
            sys::rf_stream_hold(
                self.raw,
                millis(stall),
                Some(on_hold::<F>),
                user,
                Some(destroy::<F>),
                &mut raw,
            )
        });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<F>(user) };
            return Err(e);
        }
        Ok(Hold { raw })
    }

    /// The WebRTC and RTSP sessions playing the stream now (API 0.4). The
    /// host's own uses (holds, taps, feeds, recordings) don't count, so a
    /// stream opened for WebRTC can be closed once both are 0.
    pub fn viewers(&self) -> Result<Viewers> {
        let (mut webrtc, mut rtsp) = (0, 0);
        // SAFETY: a live stream; both are writable.
        check(unsafe { sys::rf_stream_viewers(self.raw, &mut webrtc, &mut rtsp) })?;
        Ok(Viewers { webrtc, rtsp })
    }

    /// Taps the stream's video: every access unit, in order, from the next
    /// keyframe. `queue_bytes` (0: 16 MiB) bounds what waits for the
    /// closure; past it units are dropped up to a keyframe
    /// ([`TapItem::Gap`]).
    pub fn tap<F>(&self, queue_bytes: u64, on_item: F) -> Result<Tap>
    where
        F: Fn(TapItem<'_>) + Send + Sync + 'static,
    {
        let user = into_user(on_item);
        let mut raw = ptr::null_mut();
        // SAFETY: as for `hold`.
        let r = check(unsafe {
            sys::rf_tap_open(
                self.raw,
                queue_bytes,
                Some(on_tap::<F>),
                user,
                Some(destroy::<F>),
                &mut raw,
            )
        });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<F>(user) };
            return Err(e);
        }
        Ok(Tap { raw })
    }

    /// Decodes the stream's video and hands each picture to `on_picture`.
    /// A slow closure gets the newest pictures; older ones are dropped.
    pub fn feed<F>(&self, config: FeedConfig, on_picture: F) -> Result<Feed>
    where
        F: Fn(&Picture<'_>) + Send + Sync + 'static,
    {
        let c = sys::rf_feed_config {
            size: size_of::<sys::rf_feed_config>() as u32,
            width: config.width,
            height: config.height,
            format: config.format.raw(),
            keyframes_only: config.keyframes_only,
            interval_ms: millis(config.interval),
            hardware: config.hardware,
        };
        let user = into_user(on_picture);
        let mut raw = ptr::null_mut();
        // SAFETY: as for `hold`; `c` is sized.
        let r = check(unsafe {
            sys::rf_feed_open(
                self.raw,
                &c,
                Some(on_feed::<F>),
                user,
                Some(destroy::<F>),
                &mut raw,
            )
        });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<F>(user) };
            return Err(e);
        }
        Ok(Feed { raw })
    }

    /// The stream's picture now, from its next keyframe within 5 s, at
    /// `width` x `height` (0 x 0: the camera's size). No keyframe in time
    /// is [`crate::ErrorKind::NotFound`].
    pub fn snapshot(
        &self,
        width: u32,
        height: u32,
        format: ImageFormat,
    ) -> Result<Completion<Result<Vec<u8>>>> {
        let (tx, rx) = completion();
        let user = into_user(std::sync::Mutex::new(tx));
        let (format, quality) = format.raw();
        type Tx = std::sync::Mutex<Sender<Result<Vec<u8>>>>;
        // SAFETY: a live handle; `user` is a `Tx` that `destroy::<Tx>` frees.
        let r = check(unsafe {
            sys::rf_snapshot(
                self.raw,
                width,
                height,
                format,
                quality,
                Some(on_snapshot),
                user,
                Some(destroy::<Tx>),
            )
        });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<Tx>(user) };
            return Err(e);
        }
        Ok(rx)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: a live handle, freed once.
        unsafe { sys::rf_stream_free(self.raw) };
    }
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream").finish_non_exhaustive()
    }
}

fn millis(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// How a stream redials after its connection ends or a dial fails. A zero
/// field (or `Some(0)`) means the library's default, which
/// [`Reconnect::default`] spells out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reconnect {
    /// A session that runs this long is stable: it clears the failures, and
    /// from then on the circuit never opens.
    pub stable_after: Duration,
    /// Failures (failed dials, or sessions shorter than `stable_after`)
    /// before any stable session that open the circuit; `None` never opens
    /// it.
    pub circuit_failures: Option<u32>,
    /// How long an open circuit waits before dialing again.
    pub circuit_open_for: Duration,
    /// The longest wait between redials once a session has been stable.
    /// The first five redials wait 1 s, then 2 s, 4 s and so on up to this.
    pub max_delay_after_stable: Duration,
}

impl Default for Reconnect {
    fn default() -> Self {
        Self {
            stable_after: Duration::from_secs(30),
            circuit_failures: Some(5),
            circuit_open_for: Duration::from_secs(300),
            max_delay_after_stable: Duration::from_secs(5),
        }
    }
}

/// A hold's state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldState {
    /// Being added, or added and waiting for the first video.
    Connecting,
    /// Video flows, in this codec ("H264", "H265", ...).
    Live {
        /// The codec.
        codec: String,
    },
    /// The camera can't be reached, or no video came for the stall time.
    Down {
        /// Why.
        reason: String,
    },
}

unsafe extern "C" fn on_hold<F: Fn(HoldState)>(
    user: *mut c_void,
    event: *const sys::rf_hold_event,
) {
    // SAFETY: `user` is an `F` alive through the call; `event` is valid
    // for the call, its strings borrowed.
    let (f, e) = unsafe { (get::<F>(user), &*event) };
    // SAFETY: as above.
    let s = |p| unsafe { borrowed(p) }.into_owned();
    let state = match e.state {
        sys::RF_HOLD_LIVE => HoldState::Live { codec: s(e.codec) },
        sys::RF_HOLD_DOWN => HoldState::Down {
            reason: s(e.reason),
        },
        _ => HoldState::Connecting,
    };
    guard((), || f(state));
}

/// A stream held connected; dropping it lets go (waiting for a call
/// running on another thread).
pub struct Hold {
    raw: *mut sys::rf_hold,
}

/// An access unit from a tap, borrowed for the call.
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    /// Annex B: start codes, parameter sets before a keyframe.
    pub data: &'a [u8],
    /// Decode time on the stream's timeline, microseconds.
    pub dts_us: i64,
    /// Presentation time, microseconds.
    pub pts_us: i64,
    /// The camera's wall clock (Unix microseconds), when it sends one.
    pub wall_us: Option<i64>,
    /// A keyframe.
    pub keyframe: bool,
    /// "H264" or "H265".
    pub codec: &'a str,
}

/// One item of a tap.
#[derive(Clone, Copy, Debug)]
pub enum TapItem<'a> {
    /// An access unit.
    Frame(Frame<'a>),
    /// Units were dropped; the next is a keyframe.
    Gap,
    /// The camera was dialed again: a new session follows.
    Redial,
    /// The codec or its parameters changed.
    Params,
}

unsafe extern "C" fn on_tap<F: Fn(TapItem<'_>)>(
    user: *mut c_void,
    kind: u32,
    frame: *const sys::rf_frame,
) {
    // SAFETY: `user` is an `F` alive through the call.
    let f = unsafe { get::<F>(user) };
    let item = match kind {
        sys::RF_TAP_GAP => TapItem::Gap,
        sys::RF_TAP_REDIAL => TapItem::Redial,
        sys::RF_TAP_PARAMS => TapItem::Params,
        _ if frame.is_null() => return,
        _ => {
            // SAFETY: a frame valid for the call, its data and codec borrowed.
            let fr = unsafe { &*frame };
            let codec = if fr.codec.is_null() {
                ""
            } else {
                // SAFETY: as above; the codec is ASCII.
                unsafe { std::ffi::CStr::from_ptr(fr.codec) }
                    .to_str()
                    .unwrap_or("")
            };
            TapItem::Frame(Frame {
                // SAFETY: `len` bytes at `data`, valid for the call.
                data: unsafe { bytes(fr.data, fr.len) },
                dts_us: fr.dts_us,
                pts_us: fr.pts_us,
                wall_us: fr.has_wall.then_some(fr.wall_us),
                keyframe: fr.keyframe,
                codec,
            })
        }
    };
    guard((), || f(item));
}

/// # Safety
/// `data` is NULL with `len` 0, or valid for `len` bytes for `'a`.
pub(crate) unsafe fn bytes<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if data.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: the caller's promise.
    unsafe { std::slice::from_raw_parts(data, len) }
}

/// Who plays a stream: sessions, each counted once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewers {
    /// WebRTC sessions.
    pub webrtc: u32,
    /// RTSP sessions.
    pub rtsp: u32,
}

/// A stream tapped; dropping it removes the tap.
pub struct Tap {
    raw: *mut sys::rf_tap,
}

/// A decoded picture's layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PixelFormat {
    /// One byte per pixel, luma only.
    #[default]
    Gray8,
    /// Three bytes per pixel, R G B.
    Rgb24,
    /// Luma, then interleaved U V at half size.
    Nv12,
    /// Planar Y, U, V at 4:2:0.
    I420,
}

impl PixelFormat {
    pub(crate) fn raw(self) -> u32 {
        match self {
            Self::Gray8 => sys::RF_PIXEL_GRAY8,
            Self::Rgb24 => sys::RF_PIXEL_RGB24,
            Self::Nv12 => sys::RF_PIXEL_NV12,
            Self::I420 => sys::RF_PIXEL_I420,
        }
    }

    fn from_raw(raw: u32) -> Self {
        match raw {
            sys::RF_PIXEL_RGB24 => Self::Rgb24,
            sys::RF_PIXEL_NV12 => Self::Nv12,
            sys::RF_PIXEL_I420 => Self::I420,
            _ => Self::Gray8,
        }
    }
}

/// What a feed decodes and how often.
#[derive(Clone, Copy, Debug, Default)]
pub struct FeedConfig {
    /// 0 with `height` 0: the camera's own size.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// The pictures' layout.
    pub format: PixelFormat,
    /// Decode keyframes only (unless they are more than 4 s apart).
    pub keyframes_only: bool,
    /// Least stream time between pictures; zero for every one.
    pub interval: Duration,
    /// Decode on the engine's GPU when it has one.
    pub hardware: bool,
}

/// A decoded picture, packed without padding, borrowed for the call.
#[derive(Clone, Copy, Debug)]
pub struct Picture<'a> {
    /// Its size.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// Its layout.
    pub format: PixelFormat,
    /// The pixels.
    pub data: &'a [u8],
    /// Presentation time of the frame it came from, microseconds.
    pub pts_us: i64,
    /// The size the camera sends.
    pub source_width: u32,
    /// See `source_width`.
    pub source_height: u32,
}

unsafe extern "C" fn on_feed<F: Fn(&Picture<'_>)>(user: *mut c_void, p: *const sys::rf_picture) {
    if p.is_null() {
        return;
    }
    // SAFETY: `user` is an `F` alive through the call; the picture and its
    // data are valid for the call.
    let (f, p) = unsafe { (get::<F>(user), &*p) };
    let picture = Picture {
        width: p.width,
        height: p.height,
        format: PixelFormat::from_raw(p.format),
        // SAFETY: as above.
        data: unsafe { bytes(p.data, p.len) },
        pts_us: p.pts_us,
        source_width: p.source_width,
        source_height: p.source_height,
    };
    guard((), || f(&picture));
}

/// A stream being decoded; dropping it stops decoding.
pub struct Feed {
    raw: *mut sys::rf_feed,
}

/// A snapshot's image format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    /// JPEG at this quality, 1 to 100 (0 gives 80).
    Jpeg {
        /// The quality.
        quality: u8,
    },
    /// PNG, lossless.
    Png,
}

impl ImageFormat {
    /// The `RF_IMAGE_*` code and the quality.
    pub(crate) fn raw(self) -> (u32, u32) {
        match self {
            Self::Jpeg { quality } => (sys::RF_IMAGE_JPEG, u32::from(quality)),
            Self::Png => (sys::RF_IMAGE_PNG, 0),
        }
    }
}

unsafe extern "C" fn on_snapshot(
    user: *mut c_void,
    status: sys::rf_status,
    data: *const u8,
    len: usize,
) {
    // SAFETY: `user` is the snapshot's sender, alive through the call; the
    // image is valid for the call.
    let tx = unsafe { get::<std::sync::Mutex<Sender<Result<Vec<u8>>>>>(user) };
    let result = match check(status) {
        // SAFETY: as above.
        Ok(()) => Ok(unsafe { bytes(data, len) }.to_vec()),
        Err(e) => Err(e),
    };
    if let Ok(mut tx) = tx.lock() {
        tx.send(result);
    }
}

macro_rules! handle_drop {
    ($t:ty, $free:ident) => {
        // SAFETY: the C interface may be called from any thread at once.
        unsafe impl Send for $t {}
        // SAFETY: as above.
        unsafe impl Sync for $t {}
        impl Drop for $t {
            fn drop(&mut self) {
                // SAFETY: a live handle, freed once. Refused only from the
                // object's own callback, which the crate docs forbid.
                unsafe { sys::$free(self.raw) };
            }
        }
        impl std::fmt::Debug for $t {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_struct(stringify!($t)).finish_non_exhaustive()
            }
        }
    };
}
pub(crate) use handle_drop;

handle_drop!(Hold, rf_hold_free);
handle_drop!(Tap, rf_tap_free);
handle_drop!(Feed, rf_feed_free);
