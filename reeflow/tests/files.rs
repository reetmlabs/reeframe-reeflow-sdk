//! Media files through the safe layer: a clip from access units, its
//! summary, an export, encodes (AV1 everywhere, H.264 when an encoder is
//! here), still images, and the test camera feeding a stream.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::wait_for;
use reeflow::{
    Anchor, ClipFrame, Codec, EncodeJob, Engine, EngineConfig, ErrorKind, ExportPiece, FeedConfig,
    ImageFormat, Overlay, Picture, PixelFormat, Speed, Stream, TapItem, TestCamera, encode_files,
    encode_image, h264_encoder, mp4_export, mp4_inspect, mp4_write_clip, video_size,
};

/// 50 frames of 320x180 H.264 at 25 fps, a keyframe every 25 (see
/// `data/ORIGIN.txt`).
const BARS: &[u8] = include_bytes!("data/bars-320x180.h264");

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("reeflow-files-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The clip as a tap gives it: one Annex B access unit per picture, the
/// parameter sets in front of each keyframe.
fn access_units() -> Vec<(Vec<u8>, bool)> {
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

fn write_bars(path: &Path) {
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

#[test]
fn clips_summaries_and_exports() {
    let dir = Dir::new("clips");
    let clip = dir.join("clip.mp4");
    write_bars(&clip);

    let units = access_units();
    assert_eq!(video_size(Codec::H264, &units[0].0).unwrap(), (320, 180));
    assert_eq!(
        video_size(Codec::H264, &units[1].0).unwrap_err().kind,
        ErrorKind::NotFound
    );

    let m = mp4_inspect(&clip).unwrap();
    assert_eq!(m.codec, Some(Codec::H264));
    assert_eq!(m.sample_entry, "avc1");
    assert_eq!((m.width, m.height), (320, 180));
    assert_eq!((m.frames, m.keyframes), (50, 2));
    assert!(m.starts_with_keyframe);
    assert_eq!(m.duration, Duration::from_secs(2));
    let (num, den) = m.fps.unwrap();
    assert_eq!(num / den, 25);
    assert_eq!(
        mp4_inspect(&dir.join("missing.mp4")).unwrap_err().kind,
        ErrorKind::NotFound
    );

    // An existing file is refused and kept.
    let frames = [ClipFrame {
        data: &units[0].0,
        pts_us: 0,
        keyframe: true,
    }];
    let busy = mp4_write_clip(&clip, Codec::H264, &frames).unwrap_err();
    assert_eq!(busy.error.kind, ErrorKind::Busy);
    // No keyframe.
    let none = mp4_write_clip(
        &dir.join("none.mp4"),
        Codec::H264,
        &[ClipFrame {
            data: &units[1].0,
            pts_us: 0,
            keyframe: false,
        }],
    )
    .unwrap_err();
    assert_eq!(none.error.kind, ErrorKind::NotFound);

    let out = dir.join("export.mp4");
    let pieces = [
        ExportPiece {
            path: &clip,
            start: None,
            stop: None,
        },
        ExportPiece {
            path: &clip,
            start: Some(Duration::from_millis(1500)),
            stop: Some(Duration::from_millis(1800)),
        },
    ];
    let e = mp4_export(&pieces, &out).unwrap();
    assert_eq!(e.frames, 70);
    assert_eq!(e.start, Duration::ZERO);
    assert_eq!(mp4_inspect(&out).unwrap().frames, 70);
    let missing = dir.join("missing.mp4");
    let bad = [
        pieces[0],
        ExportPiece {
            path: &missing,
            start: None,
            stop: None,
        },
    ];
    let failed = mp4_export(&bad, &dir.join("bad.mp4")).unwrap_err();
    assert_eq!(failed.error.kind, ErrorKind::NotFound);
    assert_eq!(failed.input, Some(1));
}

#[test]
fn encodes_with_an_overlay() {
    let dir = Dir::new("encodes");
    let clip = dir.join("clip.mp4");
    write_bars(&clip);
    let out = dir.join("av1.mp4");
    let job = EncodeJob {
        codec: Codec::Av1,
        kbps: 400,
        speed: Speed::Fast,
        overlay: Some(Overlay {
            width: 16,
            height: 16,
            rgba: [255, 255, 255, 255].repeat(16 * 16),
            anchor: Anchor::BottomRight,
            margin: 8,
            opacity: 60,
        }),
        ..EncodeJob::default()
    };
    let info = encode_files(&[&clip, &clip], &out, &job).unwrap();
    assert_eq!(info.frames, 100);
    assert_eq!(info.duration, Duration::from_secs(4));
    assert_eq!((info.width, info.height), (320, 180));
    assert_eq!(info.encoder, "libsvtav1");
    let m = mp4_inspect(&out).unwrap();
    assert_eq!(m.codec, Some(Codec::Av1));
    assert_eq!(m.frames, 100);

    let small = encode_files(
        &[&clip],
        &dir.join("small.mp4"),
        &EncodeJob {
            size: Some((161, 91)),
            overlay: None,
            ..job.clone()
        },
    )
    .unwrap();
    assert_eq!((small.width, small.height), (160, 90));

    let missing = dir.join("missing.mp4");
    let failed = encode_files(&[&clip, &missing], &dir.join("x.mp4"), &job).unwrap_err();
    assert_eq!(failed.error.kind, ErrorKind::NotFound);
    assert_eq!(failed.input, Some(1));
    let bad_rate = EncodeJob { kbps: 0, ..job };
    let refused = encode_files(&[&clip], &dir.join("x.mp4"), &bad_rate).unwrap_err();
    assert_eq!(refused.error.kind, ErrorKind::InvalidArg);
    assert!(!dir.join("x.mp4").exists());

    match h264_encoder() {
        Ok(name) => {
            assert!(["openh264", "h264_vaapi", "h264_nvenc"].contains(&name.as_str()));
            let h264 = encode_files(
                &[&clip],
                &dir.join("h264.mp4"),
                &EncodeJob {
                    codec: Codec::H264,
                    kbps: 600,
                    ..EncodeJob::default()
                },
            )
            .unwrap();
            assert_eq!(h264.encoder, name);
            assert_eq!(h264.frames, 50);
            assert_eq!(
                mp4_inspect(&dir.join("h264.mp4")).unwrap().codec,
                Some(Codec::H264)
            );
        }
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Unsupported);
            assert!(e.message.contains("OpenH264"), "{}", e.message);
        }
    }
}

#[test]
fn images_from_pictures() {
    let gray: Vec<u8> = (0..16 * 8).map(|v| (v * 2) as u8).collect();
    let picture = Picture {
        width: 16,
        height: 8,
        format: PixelFormat::Gray8,
        data: &gray,
        pts_us: 0,
        source_width: 16,
        source_height: 8,
    };
    let jpeg = encode_image(&picture, ImageFormat::Jpeg { quality: 0 }).unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let png = encode_image(&picture, ImageFormat::Png).unwrap();
    assert_eq!(&png[..4], b"\x89PNG");
    let short = Picture {
        data: &gray[..10],
        ..picture
    };
    assert_eq!(
        encode_image(&short, ImageFormat::Png).unwrap_err().kind,
        ErrorKind::InvalidArg
    );
    let i420 = Picture {
        format: PixelFormat::I420,
        ..picture
    };
    assert_eq!(
        encode_image(&i420, ImageFormat::Png).unwrap_err().kind,
        ErrorKind::Unsupported
    );
}

#[test]
fn the_test_camera_feeds_a_stream() {
    let dir = Dir::new("camera");
    let clip = dir.join("clip.mp4");
    write_bars(&clip);
    let engine = Engine::new(EngineConfig {
        decode_threads: 1,
        ..EngineConfig::default()
    })
    .unwrap();
    assert_eq!(
        TestCamera::start(&engine, &dir.join("missing.mp4"), "127.0.0.1:0")
            .unwrap_err()
            .kind,
        ErrorKind::Io
    );
    let camera = TestCamera::start(&engine, &clip, "127.0.0.1:0").unwrap();
    assert!(camera.url().starts_with("rtsp://127.0.0.1:"));
    assert_eq!(camera.sessions(), 0);

    let stream = Stream::open(&engine, Some("test"), &[camera.url()]).unwrap();
    let size = Arc::new(Mutex::new(None));
    let seen = size.clone();
    let tap = stream
        .tap(0, move |item| {
            if let TapItem::Frame(f) = item
                && f.keyframe
            {
                *seen.lock().unwrap() = video_size(Codec::H264, f.data).ok();
            }
        })
        .unwrap();
    let thumbnail = Arc::new(Mutex::new(Vec::new()));
    let kept = thumbnail.clone();
    let feed = stream
        .feed(
            FeedConfig {
                format: PixelFormat::Rgb24,
                keyframes_only: true,
                ..FeedConfig::default()
            },
            move |p| {
                if let Ok(jpeg) = encode_image(p, ImageFormat::Jpeg { quality: 75 }) {
                    *kept.lock().unwrap() = jpeg;
                }
            },
        )
        .unwrap();
    assert!(wait_for(Duration::from_secs(10), || size
        .lock()
        .unwrap()
        .is_some()
        && !thumbnail.lock().unwrap().is_empty()));
    assert_eq!(*size.lock().unwrap(), Some((320, 180)));
    assert_eq!(&thumbnail.lock().unwrap()[..2], &[0xFF, 0xD8]);
    assert!(camera.sessions() >= 1);
    drop(feed);
    drop(tap);
    drop(stream);
    drop(camera);
    assert!(engine.close().is_ok());
}
