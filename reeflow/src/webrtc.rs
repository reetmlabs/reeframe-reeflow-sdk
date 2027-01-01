//! The WebRTC server: live, playback and talk sessions.

use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reeflow_sys as sys;

use crate::callback::{Completion, Sender, completion, destroy, get, guard, into_user, reclaim};
use crate::engine::Engine;
use crate::stream::{Stream, handle_drop};
use crate::{Error, ErrorKind, Result, borrowed, check, cstring, text, write_c};

/// How the server runs; zero means the default.
#[derive(Clone, Debug)]
pub struct WebRtcConfig {
    /// UDP address for media, such as "0.0.0.0:8555"; port 0 picks one.
    pub bind: String,
    /// Addresses announced as host candidates, separated by commas (SDK
    /// 0.7.4 and newer), such as "10.0.0.5,fd00::5": each an IP, with the
    /// bound port (SDK 0.3.1 and newer), or IP:port, such as
    /// "203.0.113.7:40000" (a port forwarded to the bound one). `None`
    /// announces the bound address, which peers can't use on a wildcard
    /// bind. [`WebRtc::set_announce`] changes the list later.
    pub announce: Option<String>,
    /// Sessions at once; 0 gives 64.
    pub max_sessions: u32,
    /// A session that doesn't connect, or stays disconnected, this long
    /// ends; zero gives 30 s.
    pub ice_timeout: Duration,
    /// How long an offer waits for its candidates; zero gives 2 s.
    pub gathering_limit: Duration,
    /// Answer `still` requests on the engine's decode threads.
    pub stills: bool,
}

impl Default for WebRtcConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:0".into(),
            announce: None,
            max_sessions: 0,
            ice_timeout: Duration::ZERO,
            gathering_limit: Duration::ZERO,
            stills: false,
        }
    }
}

/// A camera's stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    /// The main stream.
    Main,
    /// The sub stream.
    Sub,
}

/// Who asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhoKind {
    /// A WebRTC session.
    WebRtc,
    /// An RTSP viewer.
    Rtsp,
}

/// Who asks: the engine's id, and the session id or Digest user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// A WebRTC session or an RTSP viewer.
    pub kind: WhoKind,
    /// The engine's id for it.
    pub id: u64,
    /// For WebRTC: the session id the offer gave.
    pub session_id: Option<String>,
    /// For RTSP: the Digest user.
    pub user: Option<String>,
}

/// What a playback request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayKind {
    /// The keyframe index of a range.
    Index,
    /// The frames of a range.
    Frames,
    /// A still of the frame shown at `from_us`.
    Still,
}

/// A playback request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayRequest {
    /// What it asks for.
    pub kind: PlayKind,
    /// The camera.
    pub camera: String,
    /// Unix microseconds.
    pub from_us: i64,
    /// Unix microseconds.
    pub to_us: i64,
}

/// A playback event's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayEventKind {
    /// Asked.
    Requested,
    /// Allowed.
    Granted,
    /// Refused.
    Denied,
    /// Over.
    Ended,
}

/// A playback event, for the host's audit log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayEvent {
    /// What happened.
    pub kind: PlayEventKind,
    /// Who.
    pub who: Option<Who>,
    /// The request.
    pub request: Option<PlayRequest>,
    /// Why, for denied and ended.
    pub why: Option<String>,
    /// Frames sent, when ended.
    pub frames: u64,
    /// Bytes sent, when ended.
    pub bytes: u64,
}

/// A talk event's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TalkEventKind {
    /// Asked.
    Requested,
    /// Allowed.
    Granted,
    /// Refused.
    Denied,
    /// Over.
    Ended,
}

/// A talk event, for the host's audit log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TalkEvent {
    /// What happened.
    pub kind: TalkEventKind,
    /// Who.
    pub who: Option<Who>,
    /// The camera.
    pub camera: String,
    /// Why, for denied and ended.
    pub why: Option<String>,
}

/// A live viewing event's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveEventKind {
    /// A mid of the session started playing the camera.
    Started,
    /// It stopped.
    Ended,
}

/// Live viewing, for the host's log (API 0.5): one started and one ended
/// per mid that plays a camera. Quality switches give none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEvent {
    /// What happened.
    pub kind: LiveEventKind,
    /// The WebRTC session: the engine's id (as [`Stream::viewers`] counts
    /// it) and the offer's session id.
    pub who: Option<Who>,
    /// The camera.
    pub camera: String,
    /// The session's transceiver that plays it.
    pub mid: String,
    /// What the viewer asked for at the start (main when the camera has
    /// main only).
    pub quality: Quality,
    /// Why it ended: "stopped" (live stop), "replaced" (a new live start on
    /// the mid), "stream_stopped" or "session_ended". `None` when started.
    pub why: Option<String>,
}

/// A Chunk for the catalog: its file and the Unix time of its first frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    /// The file.
    pub path: PathBuf,
    /// Unix microseconds of its first frame.
    pub started_us: i64,
}

type ResolveFn = Box<dyn Fn(&str, Quality) -> Option<Arc<Stream>> + Send + Sync>;
type PlayPermitFn = Box<dyn Fn(&Who, &PlayRequest) -> bool + Send + Sync>;
type PlayEventFn = Box<dyn Fn(&PlayEvent) + Send + Sync>;
type CatalogFn = Box<dyn Fn(&str, i64, i64) -> Vec<Chunk> + Send + Sync>;
type TalkPermitFn = Box<dyn Fn(&Who, &str) -> Option<String> + Send + Sync>;
type TalkEventFn = Box<dyn Fn(&TalkEvent) + Send + Sync>;
type EndedFn = Box<dyn Fn(&str, &str) + Send + Sync>;
type LiveEventFn = Box<dyn Fn(&LiveEvent) + Send + Sync>;
type CtlRequestFn = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// The host's side of the server; each may be `None`. They run on engine
/// threads.
#[derive(Default)]
pub struct WebRtcHosts {
    /// The stream a camera plays at a quality. The host keeps it open
    /// elsewhere (a stream dropped ends what uses it).
    pub resolve: Option<ResolveFn>,
    /// May this viewer have this index, these frames or this still?
    /// `None`: nobody plays recordings.
    pub play_permit: Option<PlayPermitFn>,
    /// Playback events.
    pub play_event: Option<PlayEventFn>,
    /// The Chunks of a camera that may hold `[from_us, to_us]`.
    pub catalog: Option<CatalogFn>,
    /// May this viewer talk to a camera? `Some(label)` allows it, the label
    /// naming the holder to others ("" gives a default). `None`: nobody.
    pub talk_permit: Option<TalkPermitFn>,
    /// Talk events.
    pub talk_event: Option<TalkEventFn>,
    /// A session the engine ended: its id and why.
    pub ended: Option<EndedFn>,
    /// Live viewing events. They run on the session's thread: return
    /// quickly.
    pub live_event: Option<LiveEventFn>,
    /// A `ctl` request of the offered session (its id, then the request's
    /// JSON text) whose type the engine doesn't handle (API 0.7). `true`
    /// takes it: the engine sends nothing and the host replies, now or
    /// later, with [`WebRtc::ctl_send`]. `false`, or `None`, gets
    /// `unsupported`. The engine's own types never come here.
    ///
    /// It runs on the session's engine thread, which waits for it: copy
    /// what you need and return. It may call [`WebRtc::ctl_send`], which
    /// doesn't wait; it must not block, or wait for another thread that
    /// calls into the engine.
    pub ctl_request: Option<CtlRequestFn>,
}

impl std::fmt::Debug for WebRtcHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebRtcHosts")
            .field("resolve", &self.resolve.is_some())
            .field("play_permit", &self.play_permit.is_some())
            .field("catalog", &self.catalog.is_some())
            .field("talk_permit", &self.talk_permit.is_some())
            .field("live_event", &self.live_event.is_some())
            .field("ctl_request", &self.ctl_request.is_some())
            .finish_non_exhaustive()
    }
}

/// # Safety
/// `w` is NULL or valid for the call, its strings borrowed.
unsafe fn who(w: *const sys::rf_who) -> Option<Who> {
    // SAFETY: the caller's promise.
    let w = unsafe { w.as_ref() }?;
    Some(Who {
        kind: if w.kind == sys::RF_WHO_RTSP {
            WhoKind::Rtsp
        } else {
            WhoKind::WebRtc
        },
        id: w.id,
        // SAFETY: as above.
        session_id: unsafe { text(w.session_id) },
        // SAFETY: as above.
        user: unsafe { text(w.user) },
    })
}

/// # Safety
/// `r` is NULL or valid for the call, its strings borrowed.
unsafe fn request(r: *const sys::rf_play_request) -> Option<PlayRequest> {
    // SAFETY: the caller's promise.
    let r = unsafe { r.as_ref() }?;
    Some(PlayRequest {
        kind: match r.kind {
            sys::RF_PLAY_FRAMES => PlayKind::Frames,
            sys::RF_PLAY_STILL => PlayKind::Still,
            _ => PlayKind::Index,
        },
        // SAFETY: as above.
        camera: unsafe { borrowed(r.camera) }.into_owned(),
        from_us: r.from_us,
        to_us: r.to_us,
    })
}

/// The hosts, and the last resolved stream when the host held no other
/// handle to it (see `on_resolve`).
struct Hosts {
    hosts: WebRtcHosts,
    last: Mutex<Option<Arc<Stream>>>,
}

unsafe extern "C" fn on_resolve(
    user: *mut c_void,
    camera: *const c_char,
    quality: u32,
) -> *const sys::rf_stream {
    // SAFETY: `user` is the server's hosts; `camera` is borrowed.
    let (h, camera) = unsafe { (get::<Hosts>(user), borrowed(camera)) };
    let Some(f) = &h.hosts.resolve else {
        return ptr::null();
    };
    let q = if quality == sys::RF_QUALITY_SUB {
        Quality::Sub
    } else {
        Quality::Main
    };
    match guard(None, || f(&camera, q)) {
        Some(stream) => {
            let raw = stream.raw.cast_const();
            // The library takes the stream after this returns. When the
            // host holds it elsewhere, that keeps it; when this was the last
            // handle, it is kept until the next resolve instead of closing
            // under the library.
            if Arc::strong_count(&stream) == 1
                && let Ok(mut last) = h.last.lock()
            {
                *last = Some(stream);
            }
            raw
        }
        None => ptr::null(),
    }
}

unsafe extern "C" fn on_play_permit(
    user: *mut c_void,
    w: *const sys::rf_who,
    r: *const sys::rf_play_request,
) -> bool {
    // SAFETY: `user` is the server's hosts; `w` and `r` are valid for the call.
    let (h, w, r) = unsafe { (get::<Hosts>(user), who(w), request(r)) };
    match (&h.hosts.play_permit, w, r) {
        (Some(f), Some(w), Some(r)) => guard(false, || f(&w, &r)),
        _ => false,
    }
}

unsafe extern "C" fn on_play_event(user: *mut c_void, e: *const sys::rf_play_event) {
    // SAFETY: `user` is the server's hosts; `e` is valid for the call.
    let (h, e) = unsafe { (get::<Hosts>(user), e.as_ref()) };
    let (Some(f), Some(e)) = (&h.hosts.play_event, e) else {
        return;
    };
    let event = PlayEvent {
        kind: match e.kind {
            sys::RF_PLAY_GRANTED => PlayEventKind::Granted,
            sys::RF_PLAY_DENIED => PlayEventKind::Denied,
            sys::RF_PLAY_ENDED => PlayEventKind::Ended,
            _ => PlayEventKind::Requested,
        },
        // SAFETY: valid for the call.
        who: unsafe { who(e.who) },
        // SAFETY: valid for the call.
        request: unsafe { request(e.request) },
        // SAFETY: valid for the call.
        why: unsafe { text(e.why) },
        frames: e.frames,
        bytes: e.bytes,
    };
    guard((), || f(&event));
}

unsafe extern "C" fn on_catalog(
    user: *mut c_void,
    camera: *const c_char,
    from_us: i64,
    to_us: i64,
    sink: *mut sys::rf_chunks,
) {
    // SAFETY: `user` is the server's hosts; `camera` is borrowed.
    let (h, camera) = unsafe { (get::<Hosts>(user), borrowed(camera)) };
    let Some(f) = &h.hosts.catalog else { return };
    for chunk in guard(Vec::new(), || f(&camera, from_us, to_us)) {
        let Some(path) = chunk.path.to_str().and_then(|p| CString::new(p).ok()) else {
            continue;
        };
        // SAFETY: `sink` is the list for this call; `path` is a C string.
        unsafe { sys::rf_chunks_add(sink, path.as_ptr(), chunk.started_us) };
    }
}

unsafe extern "C" fn on_talk_permit(
    user: *mut c_void,
    w: *const sys::rf_who,
    camera: *const c_char,
    label: *mut c_char,
    cap: usize,
) -> bool {
    // SAFETY: `user` is the server's hosts; the rest is valid for the call.
    let (h, w, camera) = unsafe { (get::<Hosts>(user), who(w), borrowed(camera)) };
    let (Some(f), Some(w)) = (&h.hosts.talk_permit, w) else {
        return false;
    };
    match guard(None, || f(&w, &camera)) {
        // A label that doesn't fit is left empty, which gives the default.
        Some(l) => {
            // SAFETY: the library gives `cap` writable bytes at `label`.
            let written = unsafe { write_c(&l, label, cap) };
            if !written && cap > 0 && !label.is_null() {
                // SAFETY: as above.
                unsafe { *label = 0 };
            }
            true
        }
        None => false,
    }
}

unsafe extern "C" fn on_talk_event(user: *mut c_void, e: *const sys::rf_talk_event) {
    // SAFETY: `user` is the server's hosts; `e` is valid for the call.
    let (h, e) = unsafe { (get::<Hosts>(user), e.as_ref()) };
    let (Some(f), Some(e)) = (&h.hosts.talk_event, e) else {
        return;
    };
    let event = TalkEvent {
        kind: match e.kind {
            sys::RF_TALK_GRANTED => TalkEventKind::Granted,
            sys::RF_TALK_DENIED => TalkEventKind::Denied,
            sys::RF_TALK_ENDED => TalkEventKind::Ended,
            _ => TalkEventKind::Requested,
        },
        // SAFETY: valid for the call.
        who: unsafe { who(e.who) },
        // SAFETY: valid for the call.
        camera: unsafe { borrowed(e.camera) }.into_owned(),
        // SAFETY: valid for the call.
        why: unsafe { text(e.why) },
    };
    guard((), || f(&event));
}

unsafe extern "C" fn on_live_event(user: *mut c_void, e: *const sys::rf_live_event) {
    // SAFETY: `user` is the server's hosts; `e` is valid for the call.
    let (h, e) = unsafe { (get::<Hosts>(user), e.as_ref()) };
    let (Some(f), Some(e)) = (&h.hosts.live_event, e) else {
        return;
    };
    let event = LiveEvent {
        kind: if e.kind == sys::RF_LIVE_ENDED {
            LiveEventKind::Ended
        } else {
            LiveEventKind::Started
        },
        // SAFETY: valid for the call.
        who: unsafe { who(e.who) },
        // SAFETY: valid for the call.
        camera: unsafe { borrowed(e.camera) }.into_owned(),
        // SAFETY: valid for the call.
        mid: unsafe { borrowed(e.mid) }.into_owned(),
        quality: if e.quality == sys::RF_QUALITY_SUB {
            Quality::Sub
        } else {
            Quality::Main
        },
        // SAFETY: valid for the call.
        why: unsafe { text(e.why) },
    };
    guard((), || f(&event));
}

unsafe extern "C" fn on_ctl_request(
    user: *mut c_void,
    session: *const c_char,
    request: *const c_char,
    len: usize,
) -> bool {
    // SAFETY: `user` is the server's hosts; `session` is borrowed.
    let (h, session) = unsafe { (get::<Hosts>(user), borrowed(session)) };
    let Some(f) = &h.hosts.ctl_request else {
        return false;
    };
    if request.is_null() {
        return false;
    }
    // SAFETY: `len` bytes of text at `request`, borrowed for the call.
    let bytes = unsafe { std::slice::from_raw_parts(request.cast::<u8>(), len) };
    let request = String::from_utf8_lossy(bytes);
    guard(false, || f(&session, &request))
}

unsafe extern "C" fn on_ended(user: *mut c_void, session: *const c_char, reason: *const c_char) {
    // SAFETY: `user` is the server's hosts; the strings are borrowed.
    let (h, session, reason) = unsafe { (get::<Hosts>(user), borrowed(session), borrowed(reason)) };
    if let Some(f) = &h.hosts.ended {
        guard((), || f(&session, &reason));
    }
}

/// An ICE server for a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IceServer {
    /// `stun:`, `turn:` or `turns:` URLs.
    pub urls: Vec<String>,
    /// For TURN.
    pub username: Option<String>,
    /// For TURN.
    pub credential: Option<String>,
}

/// The lowest live quality a session may play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lowest {
    /// Any, down to keyframes only.
    #[default]
    Any,
    /// Never keyframes only.
    Sub,
    /// Main only.
    Main,
}

/// A refused offer: the error, and the protocol's `session_error` code
/// where it has one ("too_many_sessions", "invalid_offer").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferError {
    /// What went wrong.
    pub error: Error,
    /// The protocol code.
    pub code: Option<String>,
}

impl std::fmt::Display for OfferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.code {
            Some(c) => write!(f, "{} ({c})", self.error),
            None => write!(f, "{}", self.error),
        }
    }
}

impl std::error::Error for OfferError {}

type AnswerTx = Mutex<Sender<std::result::Result<String, OfferError>>>;

unsafe extern "C" fn on_answer(
    user: *mut c_void,
    status: sys::rf_status,
    text_: *const c_char,
    code: *const c_char,
) {
    // SAFETY: `user` is the offer's sender, alive through the call; the
    // strings are borrowed.
    let (tx, body, code) = unsafe { (get::<AnswerTx>(user), text(text_), text(code)) };
    let result = if status == sys::RF_OK as sys::rf_status {
        Ok(body.unwrap_or_default())
    } else {
        Err(OfferError {
            error: Error {
                kind: ErrorKind::from_status(status),
                message: body.unwrap_or_default(),
            },
            code,
        })
    };
    if let Ok(mut tx) = tx.lock() {
        tx.send(result);
    }
}

/// A running WebRTC server; dropping it ends its sessions and waits for
/// the host functions running.
pub struct WebRtc {
    raw: *mut sys::rf_webrtc,
}

impl WebRtc {
    /// Starts the server on a UDP socket.
    pub fn start(engine: &Engine, config: WebRtcConfig, hosts: WebRtcHosts) -> Result<Self> {
        let bind = cstring(&config.bind)?;
        let announce = config.announce.as_deref().map(cstring).transpose()?;
        let ms = |d: Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
        let c = sys::rf_webrtc_config {
            size: size_of::<sys::rf_webrtc_config>() as u32,
            bind: bind.as_ptr(),
            announce: announce.as_ref().map_or(ptr::null(), |a| a.as_ptr()),
            max_sessions: config.max_sessions,
            ice_timeout_ms: ms(config.ice_timeout),
            gathering_limit_ms: ms(config.gathering_limit),
            stills: config.stills,
        };
        let user = into_user(Hosts {
            hosts,
            last: Mutex::new(None),
        });
        let h = sys::rf_webrtc_hosts {
            size: size_of::<sys::rf_webrtc_hosts>() as u32,
            resolve: Some(on_resolve),
            play_permit: Some(on_play_permit),
            play_event: Some(on_play_event),
            catalog: Some(on_catalog),
            talk_permit: Some(on_talk_permit),
            talk_event: Some(on_talk_event),
            ended: Some(on_ended),
            user,
            live_event: Some(on_live_event),
            ctl_request: Some(on_ctl_request),
            destroy: Some(destroy::<Hosts>),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; `c` and `h` are sized and live through the
        // call; `user` is a `Hosts` that `destroy` frees.
        let r = check(unsafe { sys::rf_webrtc_start(engine.raw, &c, &h, &mut raw) });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<Hosts>(user) };
            return Err(e);
        }
        Ok(Self { raw })
    }

    /// Answers a session offer, or restarts ICE when `session_id` is live
    /// already. The answer SDP comes through the completion.
    pub fn offer(
        &self,
        session_id: &str,
        sdp: &str,
        ice_servers: &[IceServer],
        lowest: Lowest,
    ) -> Result<Completion<std::result::Result<String, OfferError>>> {
        let session = cstring(session_id)?;
        let sdp = cstring(sdp)?;
        // Every string the structs point to lives until the call returns.
        let mut keep: Vec<CString> = Vec::new();
        let mut url_lists: Vec<Vec<*const c_char>> = Vec::new();
        for s in ice_servers {
            let urls = s
                .urls
                .iter()
                .map(|u| cstring(u))
                .collect::<Result<Vec<_>>>()?;
            url_lists.push(urls.iter().map(|u| u.as_ptr()).collect());
            keep.extend(urls);
        }
        let mut creds: Vec<(Option<CString>, Option<CString>)> = Vec::new();
        for s in ice_servers {
            creds.push((
                s.username.as_deref().map(cstring).transpose()?,
                s.credential.as_deref().map(cstring).transpose()?,
            ));
        }
        let servers: Vec<sys::rf_ice_server> = url_lists
            .iter()
            .zip(&creds)
            .map(|(urls, (user, cred))| sys::rf_ice_server {
                size: size_of::<sys::rf_ice_server>() as u32,
                urls: urls.as_ptr(),
                url_count: urls.len(),
                username: user.as_ref().map_or(ptr::null(), |u| u.as_ptr()),
                credential: cred.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
            })
            .collect();
        let lowest = match lowest {
            Lowest::Any => sys::RF_LOWEST_ANY,
            Lowest::Sub => sys::RF_LOWEST_SUB,
            Lowest::Main => sys::RF_LOWEST_MAIN,
        };
        let (tx, rx) = completion();
        let user = into_user(Mutex::new(tx));
        // SAFETY: a live handle; the strings and structs live through the
        // call; `user` is an `AnswerTx` that `destroy` frees.
        let r = check(unsafe {
            sys::rf_webrtc_offer(
                self.raw,
                session.as_ptr(),
                sdp.as_ptr(),
                servers.as_ptr(),
                servers.len(),
                lowest,
                Some(on_answer),
                user,
                Some(destroy::<AnswerTx>),
            )
        });
        drop(keep);
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<AnswerTx>(user) };
            return Err(e);
        }
        Ok(rx)
    }

    /// Adds a trickled ICE candidate to a session.
    pub fn candidate(&self, session_id: &str, candidate: &str) -> Result<()> {
        let (s, c) = (cstring(session_id)?, cstring(candidate)?);
        // SAFETY: a live handle and C strings.
        check(unsafe { sys::rf_webrtc_candidate(self.raw, s.as_ptr(), c.as_ptr()) })
    }

    /// Closes a session; an unknown id is ignored.
    pub fn close(&self, session_id: &str) -> Result<()> {
        let s = cstring(session_id)?;
        // SAFETY: a live handle and a C string.
        check(unsafe { sys::rf_webrtc_close(self.raw, s.as_ptr()) })
    }

    /// Sends `message` (JSON text, at most 16 KiB) on the `ctl` channel of
    /// the offered session `session_id` (API 0.7): a reply to a request
    /// `ctl_request` took, or a notice of the host's own with `"id":null`.
    /// It doesn't wait, and may be called from any thread, `ctl_request`
    /// included. [`ErrorKind::Limit`](crate::ErrorKind::Limit): over 16 KiB.
    /// [`ErrorKind::NotFound`](crate::ErrorKind::NotFound): no session with
    /// this id has an open `ctl`. Either way nothing is sent. A message for
    /// a channel that closes meanwhile, or whose client has stopped reading,
    /// is dropped.
    pub fn ctl_send(&self, session_id: &str, message: &str) -> Result<()> {
        let (s, m) = (cstring(session_id)?, cstring(message)?);
        // SAFETY: a live handle and C strings.
        check(unsafe { sys::rf_webrtc_ctl_send(self.raw, s.as_ptr(), m.as_ptr()) })
    }

    /// Announces `announce` from now on (API 0.8), in the format of
    /// [`WebRtcConfig::announce`]; `None` announces the bound address. For a
    /// host whose address changed (a DHCP renewal) or that started before
    /// the network was up. Sessions offered from now on get these host
    /// candidates, and an ICE restart adds them to its session; running
    /// sessions keep the addresses they connected on.
    /// [`ErrorKind::InvalidArg`](crate::ErrorKind::InvalidArg): a list
    /// [`WebRtc::start`] would refuse, or an address that can't be a host
    /// candidate (unspecified, multicast, IPv4 link-local); the old list
    /// stays.
    pub fn set_announce(&self, announce: Option<&str>) -> Result<()> {
        let announce = announce.map(cstring).transpose()?;
        let ptr = announce.as_ref().map_or(ptr::null(), |a| a.as_ptr());
        // SAFETY: a live handle, and NULL or a C string.
        check(unsafe { sys::rf_webrtc_set_announce(self.raw, ptr) })
    }

    /// Sessions now, including those being set up.
    pub fn sessions(&self) -> Result<u32> {
        let mut n = 0;
        // SAFETY: a live handle; `n` is writable.
        check(unsafe { sys::rf_webrtc_sessions(self.raw, &mut n) })?;
        Ok(n)
    }

    /// The UDP port the server listens on.
    pub fn port(&self) -> Result<u16> {
        let mut port = 0;
        // SAFETY: a live handle; `port` is writable.
        check(unsafe { sys::rf_webrtc_port(self.raw, &mut port) })?;
        Ok(port)
    }
}

handle_drop!(WebRtc, rf_webrtc_free);
