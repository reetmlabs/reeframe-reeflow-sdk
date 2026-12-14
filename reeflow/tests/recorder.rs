//! The recorder through the safe layer: its folder lock, camera names,
//! recovery results, and the hosts dropped once.

mod common;

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use common::{REFUSING, counter};
use reeflow::{
    Engine, EngineConfig, ErrorKind, Recorder, RecorderConfig, RecorderHosts, Recovery, Stream,
    recover_chunk,
};

#[test]
fn recorder_lock_names_and_recovery() {
    let dir = std::env::temp_dir().join(format!("reeflow-rs-rec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let engine = Engine::new(EngineConfig::default()).unwrap();
    let config = RecorderConfig {
        dir: dir.clone(),
        ..RecorderConfig::default()
    };

    let (dropped, guard) = counter();
    let hosts = RecorderHosts {
        path_for: Some(Box::new(move |camera, start| {
            let _ = &guard;
            Some(PathBuf::from(format!("{camera}-{start}.mp4")))
        })),
        ..RecorderHosts::default()
    };
    let rec = Recorder::new(&engine, config.clone(), hosts).unwrap();
    // The folder is locked; a refused recorder drops its hosts at once.
    let (refused, guard) = counter();
    let busy = Recorder::new(
        &engine,
        config.clone(),
        RecorderHosts {
            on_event: Some(Box::new(move |_| {
                let _ = &guard;
            })),
            ..RecorderHosts::default()
        },
    )
    .unwrap_err();
    assert_eq!(busy.kind, ErrorKind::Busy);
    assert_eq!(refused.load(Ordering::SeqCst), 1);

    let cam = Stream::open(&engine, Some("cam"), &[REFUSING]).unwrap();
    assert_eq!(
        rec.record(&cam, "../escape").unwrap_err().kind,
        ErrorKind::InvalidArg
    );
    assert_eq!(
        rec.record(&cam, "").unwrap_err().kind,
        ErrorKind::InvalidArg
    );
    // A camera that refuses: recording waits for it, and stops cleanly.
    let recording = rec.record(&cam, "cam").unwrap();
    drop(recording);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(rec);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    // The lock went with it.
    drop(Recorder::new(&engine, config, RecorderHosts::default()).unwrap());

    let junk = dir.join("junk.mp4");
    std::fs::write(&junk, b"not an mp4").unwrap();
    match recover_chunk(&junk).unwrap() {
        Recovery::Invalid { why } => assert!(!why.is_empty()),
        other => panic!("{other:?}"),
    }
    drop(cam);
    drop(engine);
    std::fs::remove_dir_all(&dir).unwrap();
}
