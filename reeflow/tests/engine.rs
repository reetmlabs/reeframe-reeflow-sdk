//! The engine, streams and what uses them, through the safe layer: errors
//! with messages, closures called and dropped once, and handles that
//! outlive their engine.

mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{REFUSING, counter, wait_for};
use reeflow::{
    Engine, EngineConfig, ErrorKind, FeedConfig, HoldState, ImageFormat, LogLevel, Reconnect,
    Stream,
};

#[test]
fn engine_streams_holds_taps_feeds_and_snapshots() {
    assert_eq!(reeflow::api_version(), reeflow_sys::RF_API_VERSION);
    assert!(reeflow::version().starts_with("0.2."));

    let (log_dropped, guard) = counter();
    let engine = Engine::new(EngineConfig {
        log_level: LogLevel::Debug,
        log: Some(Box::new(move |_, _, _| {
            let _ = &guard;
        })),
        ..EngineConfig::default()
    })
    .unwrap();
    // One per process.
    let busy = Engine::new(EngineConfig::default()).unwrap_err();
    assert_eq!(busy.kind, ErrorKind::Busy);
    assert!(!busy.message.is_empty());
    let bad = Engine::new(EngineConfig {
        vaapi_device: Some("a\0b".into()),
        ..EngineConfig::default()
    })
    .unwrap_err();
    assert_eq!(bad.kind, ErrorKind::InvalidArg);

    // Streams: names are unique, sources are checked.
    let cam = Stream::open(&engine, Some("cam"), &[REFUSING]).unwrap();
    assert_eq!(
        Stream::open(&engine, Some("cam"), &[REFUSING])
            .unwrap_err()
            .kind,
        ErrorKind::Busy
    );
    assert_eq!(
        Stream::open(&engine, None, &["rtsp://127.0.0.1:1/a b"])
            .unwrap_err()
            .kind,
        ErrorKind::InvalidArg
    );
    let unnamed = Stream::open(&engine, None, &[REFUSING]).unwrap();
    cam.set_source("rtsp://127.0.0.1:2/cam").unwrap();
    assert_eq!(cam.restart().unwrap(), 0);

    // Reconnect limits: the defaults, then what was set, read back.
    assert_eq!(cam.reconnect().unwrap(), Reconnect::default());
    let set = Reconnect {
        stable_after: Duration::from_secs(3),
        circuit_failures: None,
        max_delay_after_stable: Duration::from_secs(8),
        ..Reconnect::default()
    };
    cam.set_reconnect(set).unwrap();
    assert_eq!(cam.reconnect().unwrap(), set);
    // Zero fields keep the defaults.
    cam.set_reconnect(Reconnect {
        stable_after: Duration::ZERO,
        circuit_failures: Some(0),
        circuit_open_for: Duration::ZERO,
        max_delay_after_stable: Duration::ZERO,
    })
    .unwrap();
    assert_eq!(cam.reconnect().unwrap(), Reconnect::default());

    // A hold reports Connecting, then Down with a reason; dropping it
    // drops its closure once, and nothing comes after.
    let states = Arc::new(Mutex::new(Vec::new()));
    let (hold_dropped, guard) = counter();
    let seen = states.clone();
    let hold = cam
        .hold(Duration::ZERO, move |s| {
            let _ = &guard;
            seen.lock().unwrap().push(s);
        })
        .unwrap();
    let down = || matches!(states.lock().unwrap().last(), Some(HoldState::Down { reason }) if !reason.is_empty());
    assert!(wait_for(Duration::from_secs(5), down));
    assert_eq!(states.lock().unwrap()[0], HoldState::Connecting);
    assert_eq!(hold_dropped.load(Ordering::SeqCst), 0);
    drop(hold);
    assert_eq!(hold_dropped.load(Ordering::SeqCst), 1);
    let n = states.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(states.lock().unwrap().len(), n);

    // A tap and a feed of a refusing camera: nothing comes; dropped once.
    let (tap_dropped, guard) = counter();
    let tap = unnamed
        .tap(0, move |_| {
            let _ = &guard;
        })
        .unwrap();
    let (feed_dropped, guard) = counter();
    let feed = unnamed
        .feed(FeedConfig::default(), move |_| {
            let _ = &guard;
        })
        .unwrap();
    drop((tap, feed));
    assert_eq!(tap_dropped.load(Ordering::SeqCst), 1);
    assert_eq!(feed_dropped.load(Ordering::SeqCst), 1);
    // A refused feed keeps nothing: its closure is dropped at once.
    let (refused, guard) = counter();
    let err = unnamed
        .feed(
            FeedConfig {
                width: 1,
                height: 0,
                ..FeedConfig::default()
            },
            move |_| {
                let _ = &guard;
            },
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArg);
    assert_eq!(refused.load(Ordering::SeqCst), 1);

    // A snapshot with no keyframe in 5 s completes with NotFound.
    let snap = cam
        .snapshot(0, 0, ImageFormat::Jpeg { quality: 80 })
        .unwrap();
    let err = snap.wait().expect("completed").unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);

    // Handles outlive the engine: inert, then dropped cleanly.
    let late = cam.hold(Duration::ZERO, |_| {}).unwrap();
    engine.close().map_err(|(e, _)| e).unwrap();
    assert_eq!(log_dropped.load(Ordering::SeqCst), 1);
    assert_eq!(cam.restart().unwrap_err().kind, ErrorKind::Closed);
    assert_eq!(
        cam.hold(Duration::ZERO, |_| {}).unwrap_err().kind,
        ErrorKind::Closed
    );
    drop(late);
    drop((cam, unnamed));
}
