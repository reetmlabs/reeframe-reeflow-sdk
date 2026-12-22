//! Who plays a stream, and the WebRTC test viewer (API 0.4): the test
//! camera's stream played live by the viewer counts one WebRTC viewer and
//! none after live stop; a tap counts nothing; the viewer gets a still and
//! an error reply for an unknown camera.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{wait_for, write_bars};
use reeflow::{
    Engine, EngineConfig, ErrorKind, LiveQuality, Lowest, Stream, TestCamera, TestViewer,
    ViewerEvent, Viewers, WebRtc, WebRtcConfig, WebRtcHosts,
};

const LIMIT: Duration = Duration::from_secs(10);

#[test]
fn the_test_viewer_plays_live_and_counts_as_a_webrtc_viewer() {
    let dir = std::env::temp_dir().join(format!("reeflow-viewer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("bars.mp4");
    write_bars(&clip);

    let engine = Engine::new(EngineConfig::default()).unwrap();
    let camera = TestCamera::start(&engine, &clip, "127.0.0.1:0").unwrap();
    let stream = Arc::new(Stream::open(&engine, Some("cam1"), &[camera.url()]).unwrap());
    let _tap = stream.tap(0, |_| {}).unwrap();
    assert_eq!(stream.viewers().unwrap(), Viewers::default());

    let resolved = stream.clone();
    let server = WebRtc::start(
        &engine,
        WebRtcConfig {
            stills: true,
            ..WebRtcConfig::default()
        },
        WebRtcHosts {
            resolve: Some(Box::new(move |camera, _| {
                (camera == "cam1").then(|| resolved.clone())
            })),
            ..WebRtcHosts::default()
        },
    )
    .unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let viewer = TestViewer::new(&engine, 1, move |e| seen.lock().unwrap().push(e)).unwrap();
    assert!(viewer.offer().starts_with("v=0"));
    assert_eq!(viewer.mids().len(), 1);
    assert_eq!(
        viewer.answer("not sdp").unwrap_err().kind,
        ErrorKind::InvalidArg
    );
    let answer = server
        .offer("v1", viewer.offer(), &[], Lowest::Any)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    viewer.answer(&answer).unwrap();
    let has = |f: &dyn Fn(&ViewerEvent) -> bool| events.lock().unwrap().iter().any(f);
    assert!(wait_for(LIMIT, || has(&|e| *e == ViewerEvent::Ready)));

    let mid = viewer.mids()[0].clone();
    let live = viewer.live_start("cam1", LiveQuality::Auto, &mid).unwrap();
    assert!(wait_for(LIMIT, || has(&|e| matches!(e,
        ViewerEvent::Video { codec, keyframe: true, mid: m, .. } if codec == "H264" && *m == mid))));
    assert!(wait_for(LIMIT, || has(&|e| matches!(e,
        ViewerEvent::Reply(r) if r.request == live && r.kind == "quality_state"
            && r.actual.as_deref() == Some("sub")))));
    assert!(wait_for(LIMIT, || stream.viewers().unwrap().webrtc == 1));
    assert_eq!(stream.viewers().unwrap(), Viewers { webrtc: 1, rtsp: 0 });

    let bad = viewer.live_start("nosuch", LiveQuality::Sub, &mid).unwrap();
    assert!(wait_for(LIMIT, || has(&|e| matches!(e,
        ViewerEvent::Reply(r) if r.request == bad && r.code.as_deref() == Some("unknown_camera")))));
    let still = viewer.still("cam1", None, 160, 90).unwrap();
    assert!(still > bad && bad > live);
    assert!(wait_for(LIMIT, || has(&|e| matches!(e,
        ViewerEvent::Image { request, jpeg, .. } if *request == still && jpeg.starts_with(&[0xFF, 0xD8])))));

    viewer.live_stop(&mid).unwrap();
    assert!(wait_for(LIMIT, || stream.viewers().unwrap() == Viewers::default()));
    drop(viewer);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
