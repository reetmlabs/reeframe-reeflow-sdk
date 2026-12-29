//! RTSPS through the safe layer (API 0.6): the default self-signed
//! certificate, its fingerprint and PEM, a reader that pins it and plays,
//! one that doesn't and can't, a bad renewal refused, plain RTSP by
//! choice, and a bad PEM refused at start.
#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{wait_for, write_bars};
use reeflow::{
    Engine, EngineConfig, ErrorKind, RtspConfig, RtspHosts, RtspServer, RtspTls, Stream, TestCamera,
};

const LIMIT: Duration = Duration::from_secs(10);

/// Taps `url` on a new stream: the tap's item count.
fn reader(engine: &Engine, url: &str) -> (Stream, reeflow::Tap, Arc<AtomicUsize>) {
    let stream = Stream::open(engine, None, &[url]).unwrap();
    let items = Arc::new(AtomicUsize::new(0));
    let n = items.clone();
    let tap = stream
        .tap(0, move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
    (stream, tap, items)
}

#[test]
fn rtsps_by_default_with_a_pinned_certificate() {
    let dir = std::env::temp_dir().join(format!("reeflow-rtsps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("bars.mp4");
    write_bars(&clip);

    let engine = Engine::new(EngineConfig::default()).unwrap();
    let camera = TestCamera::start(&engine, &clip, "127.0.0.1:0").unwrap();
    let cam = Stream::open(&engine, Some("cam1"), &[camera.url()]).unwrap();
    let server = RtspServer::serve(&engine, RtspConfig::default(), RtspHosts::default()).unwrap();
    let port = server.port().unwrap();

    let fp = server.fingerprint().unwrap();
    assert_eq!(fp.len(), 95);
    assert!(fp.split(':').all(|p| {
        p.len() == 2
            && p.chars()
                .all(|c| c.is_ascii_digit() || ('A'..='F').contains(&c))
    }));
    let pem = server.cert().unwrap();
    assert!(pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
    assert!(pem.ends_with("-----END CERTIFICATE-----\n"));

    // A reader that pins the certificate plays and counts as an RTSP viewer.
    let url = format!("rtsps://127.0.0.1:{port}/cam1");
    let (_pinned, _tap, items) = reader(&engine, &format!("{url}#fingerprint={fp}"));
    assert!(wait_for(LIMIT, || items.load(Ordering::SeqCst) > 0));
    assert!(wait_for(LIMIT, || cam.viewers().unwrap().rtsp == 1));
    // One without the pin: a self-signed certificate under no system root.
    let (_unpinned, _tap2, none) = reader(&engine, &url);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(none.load(Ordering::SeqCst), 0);
    assert_eq!(cam.viewers().unwrap().rtsp, 1);

    // A renewal that doesn't parse is refused; the certificate stays.
    let err = server.set_cert("not PEM", "not PEM").unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArg);
    assert_eq!(server.fingerprint().unwrap(), fp);
    drop(server);

    // Plain RTSP when asked: no certificate.
    let plain = RtspServer::serve(
        &engine,
        RtspConfig {
            tls: RtspTls::Plain,
            ..RtspConfig::default()
        },
        RtspHosts::default(),
    )
    .unwrap();
    assert_eq!(plain.fingerprint().unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(plain.cert().unwrap_err().kind, ErrorKind::NotFound);
    let (_plain_reader, _tap3, plain_items) = reader(
        &engine,
        &format!("rtsp://127.0.0.1:{}/cam1", plain.port().unwrap()),
    );
    assert!(wait_for(LIMIT, || plain_items.load(Ordering::SeqCst) > 0));
    drop(plain);

    // A PEM pair that doesn't parse is refused at start.
    let err = RtspServer::serve(
        &engine,
        RtspConfig {
            tls: RtspTls::Pem {
                cert: "not PEM".into(),
                key: "not PEM".into(),
            },
            ..RtspConfig::default()
        },
        RtspHosts::default(),
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidArg);
    let _ = std::fs::remove_dir_all(&dir);
}
