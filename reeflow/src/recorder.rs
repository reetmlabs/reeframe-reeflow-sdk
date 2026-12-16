//! Recording streams to Chunks on one disk.

use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;

use reeflow_sys as sys;

use crate::callback::{destroy, get, guard, into_user, reclaim};
use crate::engine::Engine;
use crate::stream::{Stream, handle_drop};
use crate::{Error, ErrorKind, Result, borrowed, check, cstring, last_error, write_c};

/// How one disk records; zero means the default.
#[derive(Clone, Debug, Default)]
pub struct RecorderConfig {
    /// The folder the recorder locks and writes under.
    pub dir: PathBuf,
    /// A Chunk closes at the first keyframe after this long; 0 gives 300.
    pub chunk_seconds: u32,
    /// Video waiting for the disk, per camera, before whole GOPs are
    /// dropped; 0 gives 16 MiB.
    pub queue_bytes: u64,
}

/// Why footage is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapCause {
    /// The disk fell behind and whole GOPs were dropped.
    SlowDisk,
    /// The camera connection was lost and dialed again.
    SourceLost,
    /// Writing failed.
    DiskError,
    /// The disk was full.
    DiskFull,
}

/// Something a recorder tells the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecorderEvent {
    /// A Chunk was opened.
    ChunkOpened {
        /// The camera.
        camera: String,
        /// The Chunk's file.
        path: PathBuf,
        /// Unix time of its first frame, microseconds.
        started_us: i64,
    },
    /// A Chunk was closed.
    ChunkClosed {
        /// The camera.
        camera: String,
        /// The Chunk's file.
        path: PathBuf,
        /// Unix time of its first frame, microseconds.
        started_us: i64,
        /// Frames written.
        frames: u64,
        /// Its duration, microseconds.
        duration_us: i64,
        /// Its size.
        bytes: u64,
    },
    /// Footage is missing.
    Gap {
        /// The camera.
        camera: String,
        /// Why.
        cause: GapCause,
    },
    /// A camera's queue passed 80 % of its bound.
    QueueHigh {
        /// The camera.
        camera: String,
    },
    /// Recording a camera failed.
    Error {
        /// The camera.
        camera: String,
        /// What happened.
        message: String,
    },
    /// The camera's clock at a time in a Chunk.
    ClockNote {
        /// The camera.
        camera: String,
        /// The Chunk's file.
        path: PathBuf,
        /// Time in the Chunk, microseconds.
        at_us: i64,
        /// The camera's wall clock then, Unix microseconds.
        wall_us: i64,
        /// The clock jumped.
        jump: bool,
    },
    /// Writes keep failing on this disk.
    DiskFailing {
        /// What happened.
        message: String,
    },
}

type PathForFn = Box<dyn Fn(&str, i64) -> Option<PathBuf> + Send + Sync>;
type MakeRoomFn = Box<dyn Fn(&Path, u64) + Send + Sync>;
type EventFn = Box<dyn Fn(&RecorderEvent) + Send + Sync>;

/// The host's side of a recorder; each may be `None`. They run on the
/// recorder's threads.
#[derive(Default)]
pub struct RecorderHosts {
    /// Where a camera's next Chunk, starting at a Unix time in
    /// microseconds, goes; `None` (or no closure) gives
    /// `DIR/CAMERA/START_US.mp4`.
    pub path_for: Option<PathForFn>,
    /// Where Chunks go on a second disk after 3 write failures in a row.
    pub second_path: Option<PathForFn>,
    /// The disk holding a folder is full: free at least this many bytes.
    pub make_room: Option<MakeRoomFn>,
    /// Events.
    pub on_event: Option<EventFn>,
}

impl std::fmt::Debug for RecorderHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecorderHosts")
            .field("path_for", &self.path_for.is_some())
            .field("second_path", &self.second_path.is_some())
            .field("make_room", &self.make_room.is_some())
            .field("on_event", &self.on_event.is_some())
            .finish()
    }
}

fn chunk_path(
    f: &Option<PathForFn>,
    camera: *const c_char,
    start_us: i64,
    out: *mut c_char,
    cap: usize,
) -> bool {
    let Some(f) = f else { return false };
    // SAFETY: the camera name is borrowed for the call.
    let camera = unsafe { borrowed(camera) };
    match guard(None, || f(&camera, start_us)) {
        // SAFETY: the library gives `cap` writable bytes.
        Some(p) => p.to_str().is_some_and(|p| unsafe { write_c(p, out, cap) }),
        None => false,
    }
}

unsafe extern "C" fn on_path_for(
    user: *mut c_void,
    camera: *const c_char,
    start_us: i64,
    out: *mut c_char,
    cap: usize,
) -> bool {
    // SAFETY: `user` is the recorder's hosts, alive through the call.
    let h = unsafe { get::<RecorderHosts>(user) };
    chunk_path(&h.path_for, camera, start_us, out, cap)
}

unsafe extern "C" fn on_second_path(
    user: *mut c_void,
    camera: *const c_char,
    start_us: i64,
    out: *mut c_char,
    cap: usize,
) -> bool {
    // SAFETY: as above.
    let h = unsafe { get::<RecorderHosts>(user) };
    chunk_path(&h.second_path, camera, start_us, out, cap)
}

unsafe extern "C" fn on_make_room(user: *mut c_void, dir: *const c_char, bytes: u64) {
    // SAFETY: as above; `dir` is borrowed for the call.
    let (h, dir) = unsafe { (get::<RecorderHosts>(user), borrowed(dir)) };
    if let Some(f) = &h.make_room {
        guard((), || f(Path::new(dir.as_ref()), bytes));
    }
}

unsafe extern "C" fn on_event(user: *mut c_void, e: *const sys::rf_recorder_event) {
    if e.is_null() {
        return;
    }
    // SAFETY: as above; the event and its strings are valid for the call.
    let (h, e) = unsafe { (get::<RecorderHosts>(user), &*e) };
    let Some(f) = &h.on_event else { return };
    // SAFETY: as above.
    let s = |p| unsafe { borrowed(p) }.into_owned();
    let camera = s(e.camera);
    let event = match e.kind {
        sys::RF_REC_CHUNK_OPENED => RecorderEvent::ChunkOpened {
            camera,
            path: s(e.path).into(),
            started_us: e.started_us,
        },
        sys::RF_REC_CHUNK_CLOSED => RecorderEvent::ChunkClosed {
            camera,
            path: s(e.path).into(),
            started_us: e.started_us,
            frames: e.frames,
            duration_us: e.duration_us,
            bytes: e.bytes,
        },
        sys::RF_REC_GAP => RecorderEvent::Gap {
            camera,
            cause: match e.gap_cause {
                sys::RF_GAP_SLOW_DISK => GapCause::SlowDisk,
                sys::RF_GAP_DISK_ERROR => GapCause::DiskError,
                sys::RF_GAP_DISK_FULL => GapCause::DiskFull,
                _ => GapCause::SourceLost,
            },
        },
        sys::RF_REC_QUEUE_HIGH => RecorderEvent::QueueHigh { camera },
        sys::RF_REC_ERROR => RecorderEvent::Error {
            camera,
            message: s(e.message),
        },
        sys::RF_REC_CLOCK_NOTE => RecorderEvent::ClockNote {
            camera,
            path: s(e.path).into(),
            at_us: e.at_us,
            wall_us: e.wall_us,
            jump: e.jump,
        },
        sys::RF_REC_DISK_FAILING => RecorderEvent::DiskFailing {
            message: s(e.message),
        },
        _ => return,
    };
    guard((), || f(&event));
}

/// A recorder on one disk; dropping it closes every Chunk (events for them
/// come first) and stops its threads, waiting up to 10 s.
pub struct Recorder {
    raw: *mut sys::rf_recorder,
}

fn path_cstring(p: &Path) -> Result<CString> {
    let s = p.to_str().ok_or_else(|| Error {
        kind: ErrorKind::InvalidArg,
        message: format!("{} is not UTF-8", p.display()),
    })?;
    cstring(s)
}

impl Recorder {
    /// Starts a recorder for the disk holding `config.dir`, after locking
    /// that folder ([`ErrorKind::Busy`] while another recorder holds it).
    /// Recover Chunks a crash left ([`recover_chunk`]) after this and
    /// before the first [`Recorder::record`].
    pub fn new(engine: &Engine, config: RecorderConfig, hosts: RecorderHosts) -> Result<Self> {
        let dir = path_cstring(&config.dir)?;
        let c = sys::rf_recorder_config {
            size: size_of::<sys::rf_recorder_config>() as u32,
            dir: dir.as_ptr(),
            chunk_seconds: config.chunk_seconds,
            queue_bytes: config.queue_bytes,
        };
        let user = into_user(hosts);
        let h = sys::rf_recorder_hosts {
            size: size_of::<sys::rf_recorder_hosts>() as u32,
            path_for: Some(on_path_for),
            second_path: Some(on_second_path),
            make_room: Some(on_make_room),
            on_event: Some(on_event),
            user,
            destroy: Some(destroy::<RecorderHosts>),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; `c` and `h` are sized and live through the
        // call; `user` is a `RecorderHosts` that `destroy` frees.
        let r = check(unsafe { sys::rf_recorder_new(engine.raw, &c, &h, &mut raw) });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<RecorderHosts>(user) };
            return Err(e);
        }
        Ok(Self { raw })
    }

    /// Records `stream`'s video as `camera` until the recording is dropped.
    pub fn record(&self, stream: &Stream, camera: &str) -> Result<Recording> {
        let camera = cstring(camera)?;
        let mut raw = ptr::null_mut();
        // SAFETY: live handles and a C string; `raw` is writable.
        check(unsafe { sys::rf_record(self.raw, stream.raw, camera.as_ptr(), &mut raw) })?;
        Ok(Recording { raw })
    }
}

/// A stream being recorded; dropping it writes what is queued and closes
/// the open Chunk on the recorder's thread.
pub struct Recording {
    raw: *mut sys::rf_recording,
}

handle_drop!(Recorder, rf_recorder_free);
handle_drop!(Recording, rf_recording_free);

/// What [`recover_chunk`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// No Journal and the file reads: left as it is.
    Unchanged,
    /// Rebuilt from its Journal.
    Recovered {
        /// Frames kept.
        frames: u64,
        /// Frames dropped as missing or damaged.
        dropped: u64,
        /// The duration, microseconds.
        duration_us: i64,
    },
    /// No usable Journal and the file doesn't read: reported, never
    /// deleted.
    Invalid {
        /// Why.
        why: String,
    },
}

/// Recovers a Chunk a crash left open, from its Journal. Blocks on the
/// disk.
pub fn recover_chunk(path: &Path) -> Result<Recovery> {
    let p = path_cstring(path)?;
    let mut out = sys::rf_recovery {
        size: size_of::<sys::rf_recovery>() as u32,
        result: 0,
        frames: 0,
        dropped: 0,
        duration_us: 0,
    };
    // SAFETY: a C string; `out` is sized and writable.
    check(unsafe { sys::rf_recover_chunk(p.as_ptr(), &mut out) })?;
    Ok(match out.result {
        sys::RF_RECOVERY_RECOVERED => Recovery::Recovered {
            frames: out.frames,
            dropped: out.dropped,
            duration_us: out.duration_us,
        },
        sys::RF_RECOVERY_INVALID => Recovery::Invalid { why: last_error() },
        _ => Recovery::Unchanged,
    })
}
