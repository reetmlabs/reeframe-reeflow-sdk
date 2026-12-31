//! A WebRTC test viewer for host tests (API 0.4): a client session on
//! loopback that plays from a [`WebRtc`](crate::WebRtc) server as a browser
//! would. Not for production.
//!
//! ```text
//! TestViewer::new --> offer() --> WebRtc::offer --> answer --> answer()
//!   --> Ready --> live_start / index / frames / still
//! server --> Video, Reply, Index, Config, Frame, End, Image --> on_event
//! ```

use std::ffi::{c_char, c_void};
use std::ptr;
use std::time::SystemTime;

use reeflow_sys as sys;

use crate::callback::{destroy, get, guard, into_user, reclaim};
use crate::engine::Engine;
use crate::stream::{bytes, handle_drop};
use crate::{Error, ErrorKind, Result, check, cstring, text};

/// The quality a live request asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LiveQuality {
    /// The engine picks: live starts on sub and follows the bandwidth.
    #[default]
    Auto,
    /// The main stream, once the picture is up.
    Main,
    /// The sub stream.
    Sub,
}

/// One GOP of a camera's recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// Presentation time of its keyframe, µs since 1970.
    pub time_us: i64,
    /// Its length, µs.
    pub duration_us: u32,
    /// Frames in it.
    pub frames: u32,
    /// Bytes in it.
    pub bytes: u64,
}

/// Why a playback or still request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// Everything asked for was sent.
    Done,
    /// The byte limit came first; ask again from `resume_us`.
    Limit,
    /// Stopped, or the session closed.
    Stopped,
    /// Reading failed.
    Error,
}

/// A reply or notice on `ctl`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// The request it answers; 0 for a notice.
    pub request: u32,
    /// Its type, such as "quality_state", "error", "pong".
    pub kind: String,
    /// The mid (quality state).
    pub mid: Option<String>,
    /// The quality the mid plays at now, "main" or "sub" (quality state).
    pub actual: Option<String>,
    /// The error's code, such as "unknown_camera".
    pub code: Option<String>,
    /// The error's message, or the quality change's reason.
    pub text: Option<String>,
}

/// What the viewer tells the host, in order, on an engine thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// ICE and DTLS are up.
    Connected,
    /// `ctl` and `frames` are open; requests flow.
    Ready,
    /// The link is lost; it may come back, or the session ends.
    Disconnected,
    /// A live access unit.
    Video {
        /// The mid it came on.
        mid: String,
        /// "H264" or "H265".
        codec: String,
        /// It holds an IDR (H.264) or IRAP (H.265) picture.
        keyframe: bool,
        /// The access unit, Annex B.
        data: Vec<u8>,
    },
    /// A reply or notice on `ctl`.
    Reply(Reply),
    /// Keyframe index entries of a request.
    Index {
        /// The request.
        request: u32,
        /// The GOPs.
        entries: Vec<IndexEntry>,
    },
    /// The decoder setup of a playback request.
    Config {
        /// The request.
        request: u32,
        /// The codec's name.
        codec: String,
        /// Picture width.
        width: u16,
        /// Picture height.
        height: u16,
        /// The codec record (such as an avcC).
        record: Vec<u8>,
    },
    /// A recorded frame.
    Frame {
        /// The request.
        request: u32,
        /// A keyframe.
        keyframe: bool,
        /// Presentation time, µs since 1970.
        time_us: i64,
        /// How long it shows, µs.
        duration_us: u32,
        /// The frame as recorded.
        data: Vec<u8>,
    },
    /// A playback or still request ended.
    End {
        /// The request.
        request: u32,
        /// Why.
        reason: EndReason,
        /// Where to ask again from after [`EndReason::Limit`].
        resume_us: Option<i64>,
        /// Frames sent.
        frames: u64,
        /// Bytes sent.
        bytes: u64,
    },
    /// A still.
    Image {
        /// The request.
        request: u32,
        /// The time it shows, µs since 1970.
        time_us: i64,
        /// The picture, JPEG.
        jpeg: Vec<u8>,
    },
    /// A message from the engine that couldn't be read.
    Protocol(String),
    /// The session ended; nothing follows.
    Closed,
}

/// # Safety
/// `e` points to an event valid for the call.
unsafe fn event(e: &sys::rf_viewer_event) -> Option<ViewerEvent> {
    // SAFETY: the event's strings and buffers live through the call.
    let (s, data) = unsafe {
        (
            |p: *const c_char| text(p).unwrap_or_default(),
            bytes(e.data, e.len).to_vec(),
        )
    };
    // SAFETY: as above; each string is NULL or valid.
    let opt = |p: *const c_char| unsafe { text(p) };
    Some(match e.kind {
        sys::RF_VIEWER_CONNECTED => ViewerEvent::Connected,
        sys::RF_VIEWER_READY => ViewerEvent::Ready,
        sys::RF_VIEWER_DISCONNECTED => ViewerEvent::Disconnected,
        sys::RF_VIEWER_CLOSED => ViewerEvent::Closed,
        sys::RF_VIEWER_PROTOCOL => ViewerEvent::Protocol(s(e.text)),
        sys::RF_VIEWER_VIDEO => ViewerEvent::Video {
            mid: s(e.mid),
            codec: s(e.codec),
            keyframe: e.keyframe,
            data,
        },
        sys::RF_VIEWER_REPLY => ViewerEvent::Reply(Reply {
            request: e.request,
            kind: s(e.type_),
            mid: opt(e.mid),
            actual: opt(e.actual),
            code: opt(e.code),
            text: opt(e.text),
        }),
        sys::RF_VIEWER_INDEX => {
            let entries = if e.entries.is_null() || e.entry_count == 0 {
                &[][..]
            } else {
                // SAFETY: `entry_count` entries, valid through the call.
                unsafe { std::slice::from_raw_parts(e.entries, e.entry_count) }
            };
            ViewerEvent::Index {
                request: e.request,
                entries: entries
                    .iter()
                    .map(|x| IndexEntry {
                        time_us: x.time_us,
                        duration_us: x.duration_us,
                        frames: x.frames,
                        bytes: x.bytes,
                    })
                    .collect(),
            }
        }
        sys::RF_VIEWER_CONFIG => ViewerEvent::Config {
            request: e.request,
            codec: s(e.codec),
            width: e.width,
            height: e.height,
            record: data,
        },
        sys::RF_VIEWER_FRAME => ViewerEvent::Frame {
            request: e.request,
            keyframe: e.keyframe,
            time_us: e.time_us,
            duration_us: e.duration_us,
            data,
        },
        sys::RF_VIEWER_END => ViewerEvent::End {
            request: e.request,
            reason: match e.end_reason {
                sys::RF_END_DONE => EndReason::Done,
                sys::RF_END_LIMIT => EndReason::Limit,
                sys::RF_END_STOPPED => EndReason::Stopped,
                _ => EndReason::Error,
            },
            resume_us: (e.resume_us != 0).then_some(e.resume_us),
            frames: e.frames,
            bytes: e.bytes,
        },
        sys::RF_VIEWER_IMAGE => ViewerEvent::Image {
            request: e.request,
            time_us: e.time_us,
            jpeg: data,
        },
        // A kind from a newer library.
        _ => return None,
    })
}

unsafe extern "C" fn on_viewer_event<F: Fn(ViewerEvent) + Send + Sync + 'static>(
    user: *mut c_void,
    e: *const sys::rf_viewer_event,
) {
    // SAFETY: `user` is the closure, alive through the call; the event is
    // valid through the call.
    let (f, e) = unsafe { (get::<F>(user), &*e) };
    // SAFETY: as above.
    if let Some(event) = unsafe { event(e) } {
        guard((), || f(event));
    }
}

/// A WebRTC test viewer; dropping it closes the session (no event follows,
/// and the closure is dropped). Don't drop it inside its own closure.
pub struct TestViewer {
    raw: *mut sys::rf_test_viewer,
    offer: String,
    mids: Vec<String>,
}

handle_drop!(TestViewer, rf_test_viewer_free);

fn micros(t: SystemTime) -> Result<i64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_micros()).ok())
        .ok_or(Error {
            kind: ErrorKind::InvalidArg,
            message: "a time before 1970".into(),
        })
}

impl TestViewer {
    /// Starts a session on loopback with `videos` video transceivers (0
    /// gives 1), its offer ready. Events go to `on_event`.
    pub fn new<F>(engine: &Engine, videos: u32, on_event: F) -> Result<Self>
    where
        F: Fn(ViewerEvent) + Send + Sync + 'static,
    {
        let user = into_user(on_event);
        let config = sys::rf_test_viewer_config {
            size: size_of::<sys::rf_test_viewer_config>() as u32,
            videos,
            on_event: Some(on_viewer_event::<F>),
            user,
            destroy: Some(destroy::<F>),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; `config` is sized and lives through the
        // call; `user` is an `F` that `destroy` frees.
        let r = check(unsafe { sys::rf_test_viewer_new(engine.raw, &config, &mut raw) });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<F>(user) };
            return Err(e);
        }
        let mut viewer = Self {
            raw,
            offer: String::new(),
            mids: Vec::new(),
        };
        let mut offer = ptr::null();
        // SAFETY: a live viewer; `offer` is writable.
        check(unsafe { sys::rf_test_viewer_offer(raw, &mut offer) })?;
        // SAFETY: valid until the viewer is freed; copied now.
        viewer.offer = unsafe { text(offer) }.unwrap_or_default();
        for i in 0.. {
            let mut mid = ptr::null();
            // SAFETY: a live viewer; `mid` is writable.
            if check(unsafe { sys::rf_test_viewer_mid(raw, i, &mut mid) }).is_err() {
                break;
            }
            // SAFETY: as for the offer.
            viewer.mids.push(unsafe { text(mid) }.unwrap_or_default());
        }
        Ok(viewer)
    }

    /// The SDP offer, for [`WebRtc::offer`](crate::WebRtc::offer).
    pub fn offer(&self) -> &str {
        &self.offer
    }

    /// The video mids, one per camera shown at once.
    pub fn mids(&self) -> &[String] {
        &self.mids
    }

    /// Applies the server's answer and waits until it is applied.
    pub fn answer(&self, sdp: &str) -> Result<()> {
        let sdp = cstring(sdp)?;
        // SAFETY: a live viewer and a C string.
        check(unsafe { sys::rf_test_viewer_answer(self.raw, sdp.as_ptr()) })
    }

    fn request(&self, send: impl FnOnce(*mut u32) -> sys::rf_status) -> Result<u32> {
        let mut id = 0;
        check(send(&mut id))?;
        Ok(id)
    }

    /// Asks for live `camera` on `mid`; returns the request id. Requests
    /// don't wait and may be sent from the closure; the answers come as
    /// events.
    pub fn live_start(&self, camera: &str, quality: LiveQuality, mid: &str) -> Result<u32> {
        let (camera, mid) = (cstring(camera)?, cstring(mid)?);
        let quality = match quality {
            LiveQuality::Auto => sys::RF_QUALITY_AUTO,
            LiveQuality::Main => sys::RF_QUALITY_MAIN,
            LiveQuality::Sub => sys::RF_QUALITY_SUB,
        };
        // SAFETY: a live viewer, C strings and a writable id.
        self.request(|id| unsafe {
            sys::rf_test_viewer_live_start(self.raw, camera.as_ptr(), quality, mid.as_ptr(), id)
        })
    }

    /// Asks for `quality` on `mid` with a bitrate cap (API 0.7): the engine
    /// keeps the mid on a stream whose measured bitrate fits under
    /// `max_kbps` (`None`: no cap, `Some(0)` is refused). `Auto` asks for
    /// main down to keyframes only on a very weak link. The answer comes as
    /// a [`ViewerEvent::Reply`] of type `quality_state`.
    pub fn quality_set(
        &self,
        mid: &str,
        quality: LiveQuality,
        max_kbps: Option<u32>,
    ) -> Result<u32> {
        let mid = cstring(mid)?;
        let quality = match quality {
            LiveQuality::Auto => sys::RF_QUALITY_AUTO,
            LiveQuality::Main => sys::RF_QUALITY_MAIN,
            LiveQuality::Sub => sys::RF_QUALITY_SUB,
        };
        let max_kbps = match max_kbps {
            None => 0,
            Some(0) => {
                return Err(Error {
                    kind: ErrorKind::InvalidArg,
                    message: "max_kbps 0".into(),
                });
            }
            Some(k) => k,
        };
        // SAFETY: a live viewer, a C string and a writable id.
        self.request(|id| unsafe {
            sys::rf_test_viewer_quality_set(self.raw, mid.as_ptr(), quality, max_kbps, id)
        })
    }

    /// Stops live on `mid`.
    pub fn live_stop(&self, mid: &str) -> Result<u32> {
        let mid = cstring(mid)?;
        // SAFETY: as above.
        self.request(|id| unsafe { sys::rf_test_viewer_live_stop(self.raw, mid.as_ptr(), id) })
    }

    /// Asks for the keyframe index of `camera` from `from` to `to`.
    pub fn index(&self, camera: &str, from: SystemTime, to: SystemTime) -> Result<u32> {
        let camera = cstring(camera)?;
        let (from, to) = (micros(from)?, micros(to)?);
        // SAFETY: as above.
        self.request(|id| unsafe {
            sys::rf_test_viewer_index(self.raw, camera.as_ptr(), from, to, id)
        })
    }

    /// Asks for the recorded frames of `camera` from the keyframe at or
    /// before `from` to `to`.
    pub fn frames(&self, camera: &str, from: SystemTime, to: SystemTime) -> Result<u32> {
        let camera = cstring(camera)?;
        let (from, to) = (micros(from)?, micros(to)?);
        // SAFETY: as above.
        self.request(|id| unsafe {
            sys::rf_test_viewer_frames(self.raw, camera.as_ptr(), from, to, id)
        })
    }

    /// Asks for a JPEG of `camera`, at most `width` by `height`: live with
    /// `at` `None`, else the recorded frame shown at `at`.
    pub fn still(
        &self,
        camera: &str,
        at: Option<SystemTime>,
        width: u32,
        height: u32,
    ) -> Result<u32> {
        let camera = cstring(camera)?;
        let at = at.map(micros).transpose()?.unwrap_or(0);
        // SAFETY: as above.
        self.request(|id| unsafe {
            sys::rf_test_viewer_still(self.raw, camera.as_ptr(), at, width, height, id)
        })
    }

    /// Stops the playback or still request `request`.
    pub fn stop(&self, request: u32) -> Result<u32> {
        // SAFETY: as above.
        self.request(|id| unsafe { sys::rf_test_viewer_stop(self.raw, request, id) })
    }

    /// Sends `message` (a JSON object, at most 16 KiB) on `ctl` as it is,
    /// with the caller's own `id` (API 0.7): for a host's own request
    /// types, which reach its `ctl_request`. Replies come as
    /// [`ViewerEvent::Reply`] with their type and request id.
    pub fn ctl(&self, message: &str) -> Result<()> {
        let message = cstring(message)?;
        // SAFETY: a live handle and a C string.
        check(unsafe { sys::rf_test_viewer_ctl(self.raw, message.as_ptr()) })
    }
}
