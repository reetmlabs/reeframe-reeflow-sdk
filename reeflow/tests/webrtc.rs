//! The WebRTC server through the safe layer: a port picked, the announced
//! addresses changed while it runs, an offer that isn't SDP refused with
//! invalid_offer through the future, and the hosts dropped once.

mod common;

use std::sync::atomic::Ordering;

use common::counter;
use reeflow::{
    Engine, EngineConfig, ErrorKind, IceServer, Lowest, WebRtc, WebRtcConfig, WebRtcHosts,
};

#[test]
fn webrtc_server_offers_and_hosts() {
    let engine = Engine::new(EngineConfig::default()).unwrap();
    let (dropped, guard) = counter();
    let hosts = WebRtcHosts {
        ended: Some(Box::new(move |_, _| {
            let _ = &guard;
        })),
        ..WebRtcHosts::default()
    };
    let bad = WebRtc::start(
        &engine,
        WebRtcConfig {
            bind: "nope".into(),
            ..WebRtcConfig::default()
        },
        WebRtcHosts::default(),
    )
    .unwrap_err();
    assert_eq!(bad.kind, ErrorKind::InvalidArg);

    let server = WebRtc::start(&engine, WebRtcConfig::default(), hosts).unwrap();
    assert_ne!(server.port().unwrap(), 0);
    assert_eq!(server.sessions().unwrap(), 0);

    // API 0.8: a bad list is refused, and a good one or none taken.
    for bad in ["nope", "10.0.0.5,", "0.0.0.0", "a\0b"] {
        assert_eq!(
            server.set_announce(Some(bad)).unwrap_err().kind,
            ErrorKind::InvalidArg,
            "{bad}"
        );
    }
    server.set_announce(Some("127.0.0.1, fd00::5")).unwrap();
    server.set_announce(None).unwrap();

    let ice = [IceServer {
        urls: vec!["stun:127.0.0.1:3478".into()],
        ..IceServer::default()
    }];
    let answer = server.offer("s1", "v=0\r\n", &ice, Lowest::Sub).unwrap();
    let refused = answer.wait().expect("answered").unwrap_err();
    assert_eq!(refused.code.as_deref(), Some("invalid_offer"));
    assert!(!refused.error.message.is_empty());
    assert_eq!(
        server
            .offer("s1", "a\0b", &[], Lowest::Any)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidArg
    );
    server
        .candidate("unknown", "candidate:1 1 udp 1 127.0.0.1 9 typ host")
        .ok();
    server.close("unknown").unwrap();

    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(server);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
}
