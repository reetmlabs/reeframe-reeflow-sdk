//! Media files: MP4 summaries, exports, clips from tapped access units,
//! file encodes (transcode, watermark, merge), picture sizes, still images
//! and a test camera.
//!
//! ```text
//! mp4_inspect     file.mp4 --> codec, size, frames, duration, frame rate
//! mp4_export      pieces (trimmed) --copy samples--> one MP4
//! mp4_write_clip  Annex B access units (as taps give them) --> one MP4
//! encode_files    MP4s --decode, scale, overlay, encode--> one MP4
//! ```
//!
//! Every function here blocks on the disk (and an encode for as long as it
//! takes), so call them off an async executor's threads. None overwrites a
//! file: an existing output is refused with [`ErrorKind::Busy`], and a call
//! that fails leaves no output behind.

use std::ffi::{CString, c_char, c_void};
use std::fmt;
use std::path::Path;
use std::ptr;
use std::time::Duration;

use reeflow_sys as sys;

use crate::callback::guard;
use crate::engine::Engine;
use crate::stream::{ImageFormat, Picture};
use crate::{Error, ErrorKind, Result, check, cstring};

/// A video codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    /// H.264 (AVC).
    H264,
    /// H.265 (HEVC).
    H265,
    /// AV1.
    Av1,
}

impl Codec {
    fn raw(self) -> u32 {
        match self {
            Self::H264 => sys::RF_CODEC_H264,
            Self::H265 => sys::RF_CODEC_H265,
            Self::Av1 => sys::RF_CODEC_AV1,
        }
    }

    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            sys::RF_CODEC_H264 => Some(Self::H264),
            sys::RF_CODEC_H265 => Some(Self::H265),
            sys::RF_CODEC_AV1 => Some(Self::Av1),
            _ => None,
        }
    }
}

/// An MP4's video track, from its index ([`mp4_inspect`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4Info {
    /// `None` for a codec reeflow doesn't read.
    pub codec: Option<Codec>,
    /// The sample entry type, such as "avc1", "hvc1" or "av01".
    pub sample_entry: String,
    /// From the parameter sets; 0 when they don't say.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// Samples in the track.
    pub frames: u64,
    /// Keyframes among them.
    pub keyframes: u64,
    /// Whether the first sample is a keyframe.
    pub starts_with_keyframe: bool,
    /// From the first sample's decode time to the end of the last sample.
    pub duration: Duration,
    /// Frames per second as a fraction, from the median sample duration;
    /// `None` without samples.
    pub fps: Option<(u32, u32)>,
    /// Ticks per second of the track's times.
    pub timescale: u32,
}

/// What an export, a clip or an encode wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    /// Frames written.
    pub frames: u64,
    /// From the first frame to the end of the last.
    pub duration: Duration,
    /// Bytes of video written.
    pub bytes: u64,
    /// An export: where it really starts in the first piece, the keyframe
    /// at or before the requested start. Zero otherwise.
    pub start: Duration,
    /// An encode: the size encoded. Zero otherwise.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// An encode: "h264_vaapi", "h264_nvenc", "openh264" or "libsvtav1".
    /// Empty otherwise.
    pub encoder: String,
}

/// A failed export, clip or encode: the error, and which input (piece,
/// frame or file) caused it, when one did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileError {
    /// What went wrong.
    pub error: Error,
    /// The index of the input that made it fail.
    pub input: Option<usize>,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.input {
            Some(i) => write!(f, "input {i}: {}", self.error),
            None => self.error.fmt(f),
        }
    }
}

impl std::error::Error for FileError {}

impl From<Error> for FileError {
    fn from(error: Error) -> Self {
        Self { error, input: None }
    }
}

impl From<FileError> for Error {
    fn from(e: FileError) -> Self {
        e.error
    }
}

fn path_cstring(p: &Path) -> Result<CString> {
    let s = p.to_str().ok_or_else(|| Error {
        kind: ErrorKind::InvalidArg,
        message: format!("{} is not UTF-8", p.display()),
    })?;
    cstring(s)
}

/// The text of a NUL-terminated C char array.
fn array_text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn micros(us: i64) -> Duration {
    Duration::from_micros(u64::try_from(us).unwrap_or(0))
}

fn new_info() -> sys::rf_file_info {
    sys::rf_file_info {
        size: size_of::<sys::rf_file_info>() as u32,
        failed: -1,
        frames: 0,
        duration_us: 0,
        bytes: 0,
        start_us: 0,
        width: 0,
        height: 0,
        encoder: [0; sys::RF_ENCODER_NAME_MAX as usize],
    }
}

fn finish(
    status: sys::rf_status,
    out: &sys::rf_file_info,
) -> std::result::Result<FileInfo, FileError> {
    check(status).map_err(|error| FileError {
        error,
        input: usize::try_from(out.failed).ok(),
    })?;
    Ok(FileInfo {
        frames: out.frames,
        duration: micros(out.duration_us),
        bytes: out.bytes,
        start: micros(out.start_us),
        width: out.width,
        height: out.height,
        encoder: array_text(&out.encoder),
    })
}

/// Reads an MP4's index and summarises its video track. Blocks on the disk.
/// [`ErrorKind::NotFound`]: no such file; [`ErrorKind::Unsupported`]: not
/// an MP4 reeflow reads.
pub fn mp4_inspect(path: &Path) -> Result<Mp4Info> {
    let p = path_cstring(path)?;
    let mut out = sys::rf_mp4_info {
        size: size_of::<sys::rf_mp4_info>() as u32,
        codec: 0,
        sample_entry: [0; 8],
        width: 0,
        height: 0,
        frames: 0,
        keyframes: 0,
        starts_with_keyframe: false,
        duration_us: 0,
        fps_num: 0,
        fps_den: 0,
        timescale: 0,
    };
    // SAFETY: a C string; `out` is sized and writable.
    check(unsafe { sys::rf_mp4_inspect(p.as_ptr(), &mut out) })?;
    Ok(Mp4Info {
        codec: Codec::from_raw(out.codec),
        sample_entry: array_text(&out.sample_entry),
        width: out.width,
        height: out.height,
        frames: out.frames,
        keyframes: out.keyframes,
        starts_with_keyframe: out.starts_with_keyframe,
        duration: micros(out.duration_us),
        fps: (out.fps_den != 0).then_some((out.fps_num, out.fps_den)),
        timescale: out.timescale,
    })
}

/// One part of an export: a file and its range, from its first sample.
#[derive(Clone, Copy, Debug)]
pub struct ExportPiece<'a> {
    /// The MP4.
    pub path: &'a Path,
    /// `None`: from its start.
    pub start: Option<Duration>,
    /// `None`: to its end.
    pub stop: Option<Duration>,
}

fn time_us(t: Option<Duration>) -> i64 {
    t.map_or(-1, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

/// Joins `pieces`, each trimmed to its range, into a new MP4 at `out` by
/// copying samples: nothing is decoded. A trimmed piece starts on the
/// keyframe at or before its start ([`FileInfo::start`] says where).
/// Every piece must have the same codec and parameter sets
/// ([`ErrorKind::Unsupported`] otherwise: that needs [`encode_files`]).
/// [`ErrorKind::NotFound`]: a piece is missing, or the ranges hold no
/// frames. Blocks on the disk.
pub fn mp4_export(
    pieces: &[ExportPiece<'_>],
    out: &Path,
) -> std::result::Result<FileInfo, FileError> {
    let paths: Vec<CString> = pieces
        .iter()
        .map(|p| path_cstring(p.path))
        .collect::<Result<_>>()?;
    let raw: Vec<sys::rf_export_piece> = pieces
        .iter()
        .zip(&paths)
        .map(|(p, c)| sys::rf_export_piece {
            path: c.as_ptr(),
            start_us: time_us(p.start),
            stop_us: time_us(p.stop),
        })
        .collect();
    let o = path_cstring(out)?;
    let mut info = new_info();
    // SAFETY: `raw` holds `len` pieces whose C strings live in `paths`
    // through the call; `info` is sized and writable.
    let status = unsafe { sys::rf_mp4_export(raw.as_ptr(), raw.len(), o.as_ptr(), &mut info) };
    finish(status, &info)
}

/// One access unit for a clip: Annex B (start codes, parameter sets before
/// a keyframe), as a [`crate::Frame`] from a tap holds it.
#[derive(Clone, Copy, Debug)]
pub struct ClipFrame<'a> {
    /// The access unit.
    pub data: &'a [u8],
    /// Presentation time on any timeline, microseconds; the clip starts at
    /// the earliest.
    pub pts_us: i64,
    /// Whether it is a keyframe.
    pub keyframe: bool,
}

/// Writes access units (in decode order) into a new MP4 at `path`, as a
/// pre-event buffer needs. The clip starts at the first keyframe that
/// carries the parameter sets; frames before it are skipped.
/// [`ErrorKind::NotFound`]: no such keyframe. [`ErrorKind::Unsupported`]:
/// a later keyframe has other parameter sets (`input` names it), or the
/// codec is AV1. Blocks on the disk.
pub fn mp4_write_clip(
    path: &Path,
    codec: Codec,
    frames: &[ClipFrame<'_>],
) -> std::result::Result<FileInfo, FileError> {
    let p = path_cstring(path)?;
    let raw: Vec<sys::rf_clip_frame> = frames
        .iter()
        .map(|f| sys::rf_clip_frame {
            data: f.data.as_ptr(),
            len: f.data.len(),
            pts_us: f.pts_us,
            keyframe: f.keyframe,
        })
        .collect();
    let mut info = new_info();
    // SAFETY: a C string; `raw` holds `len` frames whose data `frames`
    // borrows through the call; `info` is sized and writable.
    let status = unsafe {
        sys::rf_mp4_write_clip(p.as_ptr(), codec.raw(), raw.as_ptr(), raw.len(), &mut info)
    };
    finish(status, &info)
}

/// The picture size the SPS in `data` declares: Annex B (an access unit
/// from a tap, or the SPS alone) or one SPS NAL unit without a start code.
/// [`ErrorKind::NotFound`]: no SPS that reads.
pub fn video_size(codec: Codec, data: &[u8]) -> Result<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: `data` is readable for its length; `w` and `h` are writable.
    check(unsafe { sys::rf_video_size(codec.raw(), data.as_ptr(), data.len(), &mut w, &mut h) })?;
    Ok((w, h))
}

/// Where an overlay sits: `margin` pixels in from the edges named.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Anchor {
    /// The top left corner.
    #[default]
    TopLeft,
    /// The top right corner.
    TopRight,
    /// The bottom left corner.
    BottomLeft,
    /// The bottom right corner.
    BottomRight,
    /// The centre (the margin doesn't apply).
    Center,
}

impl Anchor {
    fn raw(self) -> u32 {
        match self {
            Self::TopLeft => sys::RF_ANCHOR_TOP_LEFT,
            Self::TopRight => sys::RF_ANCHOR_TOP_RIGHT,
            Self::BottomLeft => sys::RF_ANCHOR_BOTTOM_LEFT,
            Self::BottomRight => sys::RF_ANCHOR_BOTTOM_RIGHT,
            Self::Center => sys::RF_ANCHOR_CENTER,
        }
    }
}

/// How long the encoder may take per picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    /// Balanced.
    #[default]
    Medium,
    /// Fastest, larger output.
    Fast,
    /// Smallest output for the bitrate, slowest.
    Slow,
}

impl Speed {
    fn raw(self) -> u32 {
        match self {
            Self::Medium => sys::RF_SPEED_MEDIUM,
            Self::Fast => sys::RF_SPEED_FAST,
            Self::Slow => sys::RF_SPEED_SLOW,
        }
    }
}

/// An RGBA image drawn on every picture of an encode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Overlay {
    /// Its size.
    pub width: u32,
    /// See `width`.
    pub height: u32,
    /// `width * height * 4` bytes, R G B A, row by row.
    pub rgba: Vec<u8>,
    /// Where it sits.
    pub anchor: Anchor,
    /// Pixels in from the edges the anchor names.
    pub margin: u32,
    /// 1 to 100 percent; 0 gives 100.
    pub opacity: u32,
}

/// What [`encode_files`] encodes to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodeJob {
    /// [`Codec::H264`] or [`Codec::Av1`].
    pub codec: Codec,
    /// Target bitrate, 100 to 100000 kbit/s.
    pub kbps: u32,
    /// Output size, rounded down to even; `None`: the first input's. A
    /// size the encoder can't take is encoded at the nearest one it can.
    pub size: Option<(u32, u32)>,
    /// Encoder speed.
    pub speed: Speed,
    /// Threads the encoder may use, 1 to 16; 0 gives 2.
    pub threads: u32,
    /// A keyframe at least this often; zero gives 2 s.
    pub keyframe_every: Duration,
    /// Drawn on every picture.
    pub overlay: Option<Overlay>,
}

impl Default for EncodeJob {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            kbps: 2000,
            size: None,
            speed: Speed::Medium,
            threads: 0,
            keyframe_every: Duration::ZERO,
            overlay: None,
        }
    }
}

/// Decodes the H.264 or H.265 MP4s in `inputs`, one after the other, and
/// encodes them into a new MP4 at `out` as `job` says: a transcode, a
/// watermark (with an overlay) or clips merged. Each input continues where
/// the one before ended; audio is dropped. H.264 runs on a GPU encoder
/// when one opens, else on Cisco's OpenH264 ([`set_openh264_path`]); AV1
/// on SVT-AV1. Blocks for as long as the decode and encode take.
///
/// [`ErrorKind::Unsupported`] without an H.264 encoder (the message says
/// what is missing), or for an input that isn't H.264 or H.265 (`input`
/// names it); [`ErrorKind::InvalidArg`]: a bitrate, size or overlay out of
/// range.
pub fn encode_files<P: AsRef<Path>>(
    inputs: &[P],
    out: &Path,
    job: &EncodeJob,
) -> std::result::Result<FileInfo, FileError> {
    let paths: Vec<CString> = inputs
        .iter()
        .map(|p| path_cstring(p.as_ref()))
        .collect::<Result<_>>()?;
    let ptrs: Vec<*const c_char> = paths.iter().map(|c| c.as_ptr()).collect();
    let o = path_cstring(out)?;
    let overlay = job.overlay.as_ref().map(|v| sys::rf_overlay {
        size: size_of::<sys::rf_overlay>() as u32,
        width: v.width,
        height: v.height,
        rgba: v.rgba.as_ptr(),
        len: v.rgba.len(),
        anchor: v.anchor.raw(),
        margin: v.margin,
        opacity: v.opacity,
    });
    let (width, height) = job.size.unwrap_or((0, 0));
    let raw = sys::rf_encode_job {
        size: size_of::<sys::rf_encode_job>() as u32,
        codec: job.codec.raw(),
        kbps: job.kbps,
        width,
        height,
        speed: job.speed.raw(),
        threads: job.threads,
        keyframe_ms: u32::try_from(job.keyframe_every.as_millis()).unwrap_or(u32::MAX),
        overlay: overlay.as_ref().map_or(ptr::null(), ptr::from_ref),
    };
    let mut info = new_info();
    // SAFETY: `ptrs` holds `len` C strings that live in `paths`; `raw` and
    // its overlay (with the RGBA `job` holds) live through the call; `info`
    // is sized and writable.
    let status =
        unsafe { sys::rf_encode_files(ptrs.as_ptr(), ptrs.len(), o.as_ptr(), &raw, &mut info) };
    finish(status, &info)
}

/// The H.264 encoder an encode would use now: "h264_vaapi" or
/// "h264_nvenc" when a GPU encoder opens (probed once), else "openh264"
/// when Cisco's library loads (checked on each call, so one downloaded
/// later is found). [`ErrorKind::Unsupported`] when there is none; the
/// message says what is missing.
pub fn h264_encoder() -> Result<String> {
    let mut name = [0 as c_char; sys::RF_ENCODER_NAME_MAX as usize];
    // SAFETY: `name` is writable for its length.
    check(unsafe { sys::rf_h264_encoder(name.as_mut_ptr(), name.len()) })?;
    Ok(array_text(&name))
}

/// Where Cisco's OpenH264 library is, for H.264 encoding without a GPU.
/// Set once, before the first encode ([`ErrorKind::Busy`] after that).
/// Without it, the environment variable `REEFLOW_OPENH264` names the file.
/// The SDK never ships OpenH264: the host downloads Cisco's binary.
pub fn set_openh264_path(path: &Path) -> Result<()> {
    let p = path_cstring(path)?;
    // SAFETY: a C string.
    check(unsafe { sys::rf_openh264_set_path(p.as_ptr()) })
}

unsafe extern "C" fn on_bytes(user: *mut c_void, data: *const u8, len: usize) {
    // SAFETY: `user` is the caller's `Vec<u8>`, alive through the call;
    // `data` is readable for `len` bytes during it.
    guard((), || unsafe {
        let out = &mut *user.cast::<Vec<u8>>();
        out.extend_from_slice(crate::stream::bytes(data, len));
    });
}

/// Encodes a GRAY8 or RGB24 picture (one a feed gave, or a host's own,
/// packed without padding) as JPEG or PNG: thumbnails from a feed.
/// [`ErrorKind::Unsupported`]: another pixel format.
pub fn encode_image(picture: &Picture<'_>, format: ImageFormat) -> Result<Vec<u8>> {
    let p = sys::rf_picture {
        size: size_of::<sys::rf_picture>() as u32,
        width: picture.width,
        height: picture.height,
        format: picture.format.raw(),
        data: picture.data.as_ptr(),
        len: picture.data.len(),
        pts_us: picture.pts_us,
        source_width: picture.source_width,
        source_height: picture.source_height,
    };
    let (format, quality) = format.raw();
    let mut out: Vec<u8> = Vec::new();
    // SAFETY: `p` is sized and its data lives through the call; the sink
    // runs on this thread before the call returns, with `out` alive.
    check(unsafe {
        sys::rf_image_encode(
            &p,
            format,
            quality,
            Some(on_bytes),
            ptr::from_mut(&mut out).cast(),
        )
    })?;
    Ok(out)
}

/// A test camera for host tests: an H.264 or H.265 MP4 looped over RTSP
/// from its first keyframe, paced in real time, with the parameter sets
/// before every keyframe. Any path is served, with no credentials. Not for
/// production. Dropping it stops it and ends its sessions.
pub struct TestCamera {
    raw: *mut sys::rf_test_camera,
    url: String,
}

// SAFETY: the C interface may be called from any thread.
unsafe impl Send for TestCamera {}
// SAFETY: as above; its functions only read.
unsafe impl Sync for TestCamera {}

impl fmt::Debug for TestCamera {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestCamera")
            .field("url", &self.url)
            .finish()
    }
}

impl TestCamera {
    /// Starts serving the MP4 at `path` at `bind` (such as
    /// "127.0.0.1:0"; port 0 picks one) on the engine's threads. Reads the
    /// file and binds before returning; [`ErrorKind::Io`] when either
    /// fails.
    pub fn start(engine: &Engine, path: &Path, bind: &str) -> Result<Self> {
        let p = path_cstring(path)?;
        let b = cstring(bind)?;
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; C strings; `raw` is writable.
        check(unsafe { sys::rf_test_camera_start(engine.raw, p.as_ptr(), b.as_ptr(), &mut raw) })?;
        let mut buf = [0 as c_char; 256];
        // SAFETY: a live camera; `buf` is writable for its length.
        let url = check(unsafe { sys::rf_test_camera_url(raw, buf.as_mut_ptr(), buf.len()) })
            .map(|()| array_text(&buf));
        match url {
            Ok(url) => Ok(Self { raw, url }),
            Err(e) => {
                // SAFETY: the camera just started, freed once here.
                unsafe { sys::rf_test_camera_free(raw) };
                Err(e)
            }
        }
    }

    /// Its URL, such as "rtsp://127.0.0.1:40123/cam"; any other path is
    /// served too.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// RTSP sessions that have played from it so far.
    pub fn sessions(&self) -> u32 {
        let mut n = 0;
        // SAFETY: a live camera; `n` is writable.
        let _ = check(unsafe { sys::rf_test_camera_sessions(self.raw, &mut n) });
        n
    }
}

impl Drop for TestCamera {
    fn drop(&mut self) {
        // SAFETY: a live camera, freed once.
        unsafe { sys::rf_test_camera_free(self.raw) };
    }
}
