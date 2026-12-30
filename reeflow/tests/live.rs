//! Live viewing events (API 0.5): the test viewer plays the test camera's
//! stream live, and the host hears it start (who, the camera, the mid, the
//! quality asked) and end with why: replaced by a new start on the mid,
//! stopped, and the session closed. An unknown camera gives no event. A
//! quality request with a bitrate cap (API 0.7) keeps the mid on sub while
//! main isn't known to fit, with no live event.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{wait_for, write_bars};
use reeflow::{
    Engine, EngineConfig, ErrorKind, LiveEvent, LiveEventKind, LiveQuality, Lowest, Quality,
    Stream, TestCamera, TestViewer, ViewerEvent, WebRtc, WebRtcConfig, WebRtcHosts, WhoKind,
};

const LIMIT: Duration = Duration::from_secs(10);

#[test]
fn the_host_hears_each_live_start_and_why_it_ended() {
    let dir = std::env::temp_dir().join(format!("reeflow-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("bars.mp4");
    write_bars(&clip);

    let engine = Engine::new(EngineConfig::default()).unwrap();
    let camera = TestCamera::start(&engine, &clip, "127.0.0.1:0").unwrap();
    let stream = Arc::new(Stream::open(&engine, Some("cam1"), &[camera.url()]).unwrap());
    let resolved = stream.clone();
    let log = Arc::new(Mutex::new(Vec::<LiveEvent>::new()));
    let heard = log.clone();
    let server = WebRtc::start(
        &engine,
        WebRtcConfig::default(),
        WebRtcHosts {
            resolve: Some(Box::new(move |camera, _| {
                (camera == "cam1").then(|| resolved.clone())
            })),
            live_event: Some(Box::new(move |e| heard.lock().unwrap().push(e.clone()))),
            ..WebRtcHosts::default()
        },
    )
    .unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let viewer = TestViewer::new(&engine, 1, move |e| seen.lock().unwrap().push(e)).unwrap();
    let answer = server
        .offer("v1", viewer.offer(), &[], Lowest::Any)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    viewer.answer(&answer).unwrap();
    assert!(wait_for(LIMIT, || events
        .lock()
        .unwrap()
        .contains(&ViewerEvent::Ready)));
    let mid = viewer.mids()[0].clone();
    let heard = |n: usize| wait_for(LIMIT, || log.lock().unwrap().len() >= n);
    let check = |i: usize, kind: LiveEventKind, quality: Quality, why: Option<&str>| {
        let e = log.lock().unwrap()[i].clone();
        let who = e.who.unwrap();
        assert_eq!(
            (
                e.kind,
                e.camera.as_str(),
                e.mid.as_str(),
                e.quality,
                e.why.as_deref()
            ),
            (kind, "cam1", mid.as_str(), quality, why),
            "event {i}"
        );
        assert_eq!(who.kind, WhoKind::WebRtc);
        assert_eq!(who.session_id.as_deref(), Some("v1"));
        assert_ne!(who.id, 0);
        who.id
    };

    viewer.live_start("nosuch", LiveQuality::Sub, &mid).unwrap();
    viewer.live_start("cam1", LiveQuality::Main, &mid).unwrap();
    assert!(heard(1));
    let id = check(0, LiveEventKind::Started, Quality::Main, None);

    viewer.live_start("cam1", LiveQuality::Sub, &mid).unwrap();
    assert!(heard(3));
    check(1, LiveEventKind::Ended, Quality::Main, Some("replaced"));
    check(2, LiveEventKind::Started, Quality::Sub, None);

    let asked = viewer
        .quality_set(&mid, LiveQuality::Main, Some(1))
        .unwrap();
    let reply = |request: u32| {
        events.lock().unwrap().iter().find_map(|e| match e {
            ViewerEvent::Reply(r) if r.request == request && r.kind == "quality_state" => {
                r.actual.clone()
            }
            _ => None,
        })
    };
    assert!(wait_for(LIMIT, || reply(asked).is_some()));
    assert_eq!(reply(asked).as_deref(), Some("sub"));
    assert_eq!(log.lock().unwrap().len(), 3);
    for bad in [Some(0), Some(10_000_001)] {
        let e = viewer
            .quality_set(&mid, LiveQuality::Main, bad)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidArg, "{bad:?}");
    }
    viewer.quality_set(&mid, LiveQuality::Auto, None).unwrap();

    viewer.live_stop(&mid).unwrap();
    assert!(heard(4));
    check(3, LiveEventKind::Ended, Quality::Sub, Some("stopped"));

    viewer.live_start("cam1", LiveQuality::Auto, &mid).unwrap();
    assert!(heard(5));
    check(4, LiveEventKind::Started, Quality::Sub, None);
    server.close("v1").unwrap();
    assert!(heard(6));
    assert_eq!(
        check(5, LiveEventKind::Ended, Quality::Sub, Some("session_ended")),
        id
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(log.lock().unwrap().len(), 6);

    drop(viewer);
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
