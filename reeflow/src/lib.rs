//! The reeflow SDK for Rust hosts, over libreeflow's C interface
//! (`reeflow-sys`).
//!
//! ```text
//! Engine ──> Stream ──> hold / tap / feed / snapshot
//!   │          └──────> Recorder::record, served by RtspServer and WebRtc
//!   ├──> RtspServer (accept, path rule, Digest passwords)
//!   ├──> Recorder   (Chunk paths, events)
//!   ├──> WebRtc     (resolve, playback and talk permits, offers)
//!   └──> TestCamera (an MP4 over RTSP, for host tests)
//!
//! files: mp4_inspect, mp4_export, mp4_write_clip (from taps' access
//!        units), encode_files (transcode, overlay, merge), video_size,
//!        encode_image (thumbnails), h264_encoder
//! ```
//!
//! - **Handles:** every handle frees its C object on drop. A drop waits
//!   for that object's callbacks running on other threads.
//! - **Callbacks:**
//!   - they are closures, which run on engine threads;
//!   - each is dropped exactly once, after its last call;
//!   - a closure must not drop the handle it belongs to.
//! - **Completions:** snapshots and WebRTC answers are futures, usable
//!   with any executor.
//! - **One engine per process.** Handles opened from an engine still work
//!   after it is closed: they fail with [`ErrorKind::Closed`] until dropped.

use std::ffi::{CStr, CString, c_char};
use std::fmt;

use reeflow_sys as sys;

mod callback;
mod engine;
mod files;
mod recorder;
mod rtsp;
mod stream;
mod viewer;
mod webrtc;

pub use callback::Completion;
pub use engine::{Engine, EngineConfig, LogLevel};
pub use files::{
    Anchor, ClipFrame, Codec, EncodeJob, ExportPiece, FileError, FileInfo, Mp4Info, Overlay, Speed,
    TestCamera, encode_files, encode_image, h264_encoder, mp4_export, mp4_inspect, mp4_write_clip,
    set_openh264_path, video_size,
};
pub use recorder::{
    GapCause, Recorder, RecorderConfig, RecorderEvent, RecorderHosts, Recording, Recovery,
    recover_chunk,
};
pub use rtsp::{PathAccess, RtspConfig, RtspHosts, RtspServer, RtspTls};
pub use stream::{
    Feed, FeedConfig, Frame, Hold, HoldState, ImageFormat, Picture, PixelFormat, Reconnect, Stream,
    Tap, TapItem, Viewers,
};
pub use viewer::{EndReason, IndexEntry, LiveQuality, Reply, TestViewer, ViewerEvent};
pub use webrtc::{
    Chunk, IceServer, LiveEvent, LiveEventKind, Lowest, OfferError, PlayEvent, PlayEventKind,
    PlayKind, PlayRequest, Quality, TalkEvent, TalkEventKind, WebRtc, WebRtcConfig, WebRtcHosts,
    Who, WhoKind,
};

/// What went wrong, from the C interface's `RF_E_*` codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// An argument is not valid (also a string with a NUL inside).
    InvalidArg,
    /// What the call names doesn't exist.
    NotFound,
    /// The engine was closed.
    Closed,
    /// Already exists, or already running.
    Busy,
    /// A limit was reached.
    Limit,
    /// The operating system refused.
    Io,
    /// A camera or peer refused the credentials.
    Auth,
    /// Not supported by this build or this source.
    Unsupported,
    /// The library and these bindings don't match.
    Version,
    /// Called from a callback on the object whose callback is running.
    Reentrant,
    /// The library panicked.
    Panic,
    /// Anything else, including codes newer than this crate.
    Internal(i32),
}

impl ErrorKind {
    fn from_status(status: sys::rf_status) -> Self {
        match status {
            sys::RF_E_INVALID_ARG => Self::InvalidArg,
            sys::RF_E_NOT_FOUND => Self::NotFound,
            sys::RF_E_CLOSED => Self::Closed,
            sys::RF_E_BUSY => Self::Busy,
            sys::RF_E_LIMIT => Self::Limit,
            sys::RF_E_IO => Self::Io,
            sys::RF_E_AUTH => Self::Auth,
            sys::RF_E_UNSUPPORTED => Self::Unsupported,
            sys::RF_E_VERSION => Self::Version,
            sys::RF_E_REENTRANT => Self::Reentrant,
            sys::RF_E_PANIC => Self::Panic,
            other => Self::Internal(other),
        }
    }
}

/// A failed call: its kind and the library's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// The library's message (`rf_last_error`).
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for Error {}

/// The result of a call.
pub type Result<T> = std::result::Result<T, Error>;

/// `Ok` for `RF_OK`, else the error with the calling thread's message.
fn check(status: sys::rf_status) -> Result<()> {
    if status == sys::RF_OK as sys::rf_status {
        return Ok(());
    }
    Err(Error {
        kind: ErrorKind::from_status(status),
        message: last_error(),
    })
}

fn last_error() -> String {
    // SAFETY: a NUL-terminated string owned by the library, valid until
    // this thread's next failed call; copied at once.
    unsafe { text(sys::rf_last_error()) }.unwrap_or_default()
}

/// A C string for an argument; a NUL inside is an invalid argument.
fn cstring(s: &str) -> Result<CString> {
    CString::new(s).map_err(|_| Error {
        kind: ErrorKind::InvalidArg,
        message: format!("{s:?} has a NUL inside"),
    })
}

/// An owned copy of a borrowed C string, or `None` for NULL.
///
/// # Safety
/// `p` is NULL or a NUL-terminated string valid for this call.
unsafe fn text(p: *const c_char) -> Option<String> {
    // SAFETY: the caller's promise.
    (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

/// The borrowed C string as `&str` (lossy for invalid UTF-8), "" for NULL.
///
/// # Safety
/// `p` is NULL or a NUL-terminated string that outlives `'a`.
unsafe fn borrowed<'a>(p: *const c_char) -> std::borrow::Cow<'a, str> {
    if p.is_null() {
        return "".into();
    }
    // SAFETY: the caller's promise.
    unsafe { CStr::from_ptr(p) }.to_string_lossy()
}

/// Writes `value` with its NUL into a host buffer of `cap` bytes; false
/// when it doesn't fit or has a NUL inside.
///
/// # Safety
/// `out` is writable for `cap` bytes.
unsafe fn write_c(value: &str, out: *mut c_char, cap: usize) -> bool {
    let bytes = value.as_bytes();
    if out.is_null() || bytes.len() >= cap || bytes.contains(&0) {
        return false;
    }
    // SAFETY: `bytes.len() + 1 <= cap`, and the caller promises `cap`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    true
}

/// The library's API version, `(major << 16) | minor`.
pub fn api_version() -> u32 {
    // SAFETY: no arguments.
    unsafe { sys::rf_api_version() }
}

/// The SDK release and the commit it was built from, such as
/// `"0.2.0 (3469a60)"`.
pub fn version() -> String {
    // SAFETY: a static NUL-terminated string.
    unsafe { text(sys::rf_version()) }.unwrap_or_default()
}

/// Checks the library against these bindings: while the major is 0 the
/// versions must be equal; from 1 on, the same major and a minor no lower.
fn check_api() -> Result<()> {
    let (lib, want) = (api_version(), sys::RF_API_VERSION);
    let (major, minor) = (lib >> 16, lib & 0xffff);
    let (want_major, want_minor) = (want >> 16, want & 0xffff);
    let fits = if want_major == 0 {
        lib == want
    } else {
        major == want_major && minor >= want_minor
    };
    if fits {
        Ok(())
    } else {
        Err(Error {
            kind: ErrorKind::Version,
            message: format!(
                "libreeflow is API {major}.{minor}; this crate needs {want_major}.{want_minor}"
            ),
        })
    }
}
