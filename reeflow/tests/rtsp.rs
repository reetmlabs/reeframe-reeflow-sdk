//! The RTSP server through the safe layer, plain RTSP over plain sockets: accept and
//! path closures with the viewer's address, 404 and 401, the password
//! closure asked for a Digest user, Digest without qop only where a path
//! allows it, close_path, and the hosts dropped once.

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{REFUSING, counter};
use reeflow::{
    Engine, EngineConfig, ErrorKind, PathAccess, RtspConfig, RtspHosts, RtspServer, RtspTls, Stream,
};

/// Sends one request; the status code, or 0 when the server closed.
fn ask(s: &mut TcpStream, method: &str, port: u16, path: &str, extra: &str) -> (u16, String) {
    let req = format!("{method} rtsp://127.0.0.1:{port}/{path} RTSP/1.0\r\nCSeq: 1\r\n{extra}\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return (0, String::new());
    }
    let mut buf = vec![0; 4096];
    let n = s.read(&mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
    let code = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (code, text)
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The status a DESCRIBE of `path` gets with a right Digest answer (user
/// alice, password secret) without qop, as an RFC 2069 viewer sends it.
fn rfc2069(s: &mut TcpStream, port: u16, path: &str) -> u16 {
    let (code, text) = ask(s, "DESCRIBE", port, path, "");
    assert_eq!(code, 401, "{text}");
    let nonce = text
        .split("nonce=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .expect("a nonce in the challenge");
    let uri = format!("rtsp://127.0.0.1:{port}/{path}");
    let ha1 = sha256_hex("alice:reeflow:secret");
    let ha2 = sha256_hex(&format!("DESCRIBE:{uri}"));
    let response = sha256_hex(&format!("{ha1}:{nonce}:{ha2}"));
    let auth = format!(
        "Authorization: Digest username=\"alice\", realm=\"reeflow\", nonce=\"{nonce}\", \
         uri=\"{uri}\", algorithm=SHA-256, response=\"{response}\"\r\n"
    );
    ask(s, "DESCRIBE", port, path, &auth).0
}

fn dial(port: u16) -> TcpStream {
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s
}

#[test]
fn rtsp_server_closures_and_answers() {
    let engine = Engine::new(EngineConfig::default()).unwrap();
    let _site = Stream::open(&engine, Some("site1"), &[REFUSING]).unwrap();
    let _legacy = Stream::open(&engine, Some("legacy1"), &[REFUSING]).unwrap();

    let refuse = Arc::new(AtomicBool::new(false));
    let peers = Arc::new(Mutex::new(Vec::<SocketAddr>::new()));
    let asked = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let (dropped, guard) = counter();
    let (r, p, a) = (refuse.clone(), peers.clone(), asked.clone());
    let hosts = RtspHosts {
        accept: Some(Box::new(move |peer| {
            p.lock().unwrap().push(peer);
            !r.load(Ordering::SeqCst)
        })),
        path: Some(Box::new(move |path, _peer| {
            let _ = &guard;
            match path {
                "site1" => PathAccess::Digest,
                "legacy1" => PathAccess::DigestRfc2069,
                _ => PathAccess::NotServed,
            }
        })),
        password: Some(Box::new(move |path, user| {
            a.lock().unwrap().push((path.to_string(), user.to_string()));
            Some("secret".into())
        })),
    };
    // An address that doesn't parse: refused, and the closures go at once.
    let err = RtspServer::serve(
        &engine,
        RtspConfig {
            bind: "not an address".into(),
            ..RtspConfig::default()
        },
        RtspHosts {
            path: Some(Box::new(|_, _| PathAccess::Open)),
            ..RtspHosts::default()
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Io);

    let config = RtspConfig {
        tls: RtspTls::Plain,
        ..RtspConfig::default()
    };
    let server = RtspServer::serve(&engine, config, hosts).unwrap();
    let port = server.port().unwrap();
    assert_ne!(port, 0);

    let mut s = dial(port);
    let local = s.local_addr().unwrap();
    assert_eq!(ask(&mut s, "OPTIONS", port, "site1", "").0, 200);
    assert_eq!(peers.lock().unwrap().last(), Some(&local));
    assert_eq!(ask(&mut s, "DESCRIBE", port, "hidden", "").0, 404);
    let (code, text) = ask(&mut s, "DESCRIBE", port, "site1", "");
    assert_eq!(code, 401);
    assert!(text.contains("WWW-Authenticate: Digest"));
    // A Digest answer with the server's nonce names its user: the password
    // closure is asked for it (the response itself is wrong, so still 401).
    let nonce = text
        .split("nonce=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .expect("a nonce in the challenge");
    let auth = format!(
        "Authorization: Digest username=\"alice\", realm=\"reeflow\", nonce=\"{nonce}\", \
         uri=\"rtsp://127.0.0.1:{port}/site1\", response=\"00\"\r\n"
    );
    assert_eq!(ask(&mut s, "DESCRIBE", port, "site1", &auth).0, 401);
    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .any(|(p, u)| p == "site1" && u == "alice")
    );

    // A right answer without qop (RFC 2069): refused on a Digest path, taken
    // on a DigestRfc2069 one (its camera refuses, so not 200, but not 401).
    assert_eq!(rfc2069(&mut s, port, "site1"), 401);
    assert_ne!(rfc2069(&mut s, port, "legacy1"), 401);

    // Refused by address: closed without an answer.
    refuse.store(true, Ordering::SeqCst);
    let mut refused = dial(port);
    assert_eq!(ask(&mut refused, "OPTIONS", port, "site1", "").0, 0);
    refuse.store(false, Ordering::SeqCst);

    assert_eq!(server.close_path("site1").unwrap(), 0);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    drop(server);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    // The connection ended with the server.
    assert_eq!(ask(&mut s, "OPTIONS", port, "site1", "").0, 0);
}
