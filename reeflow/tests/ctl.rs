//! The host's own `ctl` messages (API 0.7): the test viewer sends requests
//! of types the engine doesn't handle; `ctl_request` hears them with the
//! offer's session id and takes or declines them, and `ctl_send` replies
//! later or from inside the call. A declined type gets `unsupported`; the
//! engine's own types never reach the host.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use common::wait_for;
use reeflow::{
    Engine, EngineConfig, ErrorKind, Lowest, TestViewer, ViewerEvent, WebRtc, WebRtcConfig,
    WebRtcHosts,
};

const LIMIT: Duration = Duration::from_secs(10);

#[test]
fn the_host_answers_the_ctl_requests_the_engine_does_not_handle() {
    let engine = Engine::new(EngineConfig::default()).unwrap();
    let requests = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let server_cell: Arc<OnceLock<Weak<WebRtc>>> = Arc::new(OnceLock::new());
    let (seen, cell) = (requests.clone(), server_cell.clone());
    let server = Arc::new(
        WebRtc::start(
            &engine,
            WebRtcConfig::default(),
            WebRtcHosts {
                ctl_request: Some(Box::new(move |session, request| {
                    seen.lock()
                        .unwrap()
                        .push((session.to_string(), request.to_string()));
                    if request.contains(r#""type":"echo""#) {
                        let server = cell.get().and_then(Weak::upgrade).unwrap();
                        server
                            .ctl_send(session, r#"{"id":3,"type":"echoed","v":1}"#)
                            .unwrap();
                        return true;
                    }
                    request.contains(r#""type":"cameras.list""#)
                })),
                ..WebRtcHosts::default()
            },
        )
        .unwrap(),
    );
    server_cell.set(Arc::downgrade(&server)).unwrap();

    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    let viewer = TestViewer::new(&engine, 1, move |e| log.lock().unwrap().push(e)).unwrap();
    let answer = server
        .offer("v1", viewer.offer(), &[], Lowest::Any)
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    viewer.answer(&answer).unwrap();
    let has = |f: &dyn Fn(&ViewerEvent) -> bool| events.lock().unwrap().iter().any(f);
    assert!(wait_for(LIMIT, || has(&|e| *e == ViewerEvent::Ready)));
    let replied = |kind: &'static str, id: u32| move |e: &ViewerEvent| matches!(e, ViewerEvent::Reply(r) if r.kind == kind && r.request == id);

    // Taken: the host replies when it likes.
    let list = r#"{"id":1,"type":"cameras.list","v":1,"after":null}"#;
    viewer.ctl(list).unwrap();
    assert!(wait_for(LIMIT, || !requests.lock().unwrap().is_empty()));
    assert_eq!(
        std::mem::take(&mut *requests.lock().unwrap()),
        vec![("v1".to_string(), list.to_string())]
    );
    server
        .ctl_send("v1", r#"{"id":1,"type":"cameras","v":1,"cameras":[]}"#)
        .unwrap();
    assert!(wait_for(LIMIT, || has(&replied("cameras", 1))));
    // A notice of the host's own.
    server
        .ctl_send("v1", r#"{"id":null,"type":"cameras.changed","v":1}"#)
        .unwrap();
    assert!(wait_for(LIMIT, || has(&replied("cameras.changed", 0))));

    // Answered from inside the call.
    viewer.ctl(r#"{"id":3,"type":"echo","v":1}"#).unwrap();
    assert!(wait_for(LIMIT, || has(&replied("echoed", 3))));

    // Declined, and the engine's own type.
    viewer.ctl(r#"{"id":4,"type":"other","v":1}"#).unwrap();
    assert!(wait_for(LIMIT, || has(&replied("unsupported", 4))));
    viewer.ctl(r#"{"id":5,"type":"ping","v":1}"#).unwrap();
    assert!(wait_for(LIMIT, || has(&replied("pong", 5))));
    assert_eq!(requests.lock().unwrap().len(), 2, "echo and other only");
    assert!(!has(
        &|e| matches!(e, ViewerEvent::Reply(r) if r.kind == "unsupported" && r.request != 4)
    ));

    // Refusals.
    let large = format!(r#"{{"pad":"{}"}}"#, "a".repeat(16 * 1024));
    assert_eq!(
        server.ctl_send("v1", &large).unwrap_err().kind,
        ErrorKind::Limit
    );
    assert_eq!(
        server.ctl_send("nosuch", "{}").unwrap_err().kind,
        ErrorKind::NotFound
    );
    server.close("v1").unwrap();
    assert!(wait_for(LIMIT, || server.ctl_send("v1", "{}").is_err()));
    assert_eq!(
        server.ctl_send("v1", "{}").unwrap_err().kind,
        ErrorKind::NotFound
    );
    drop(viewer);
}
