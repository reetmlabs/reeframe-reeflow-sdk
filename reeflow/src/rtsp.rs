//! The RTSP server for the engine's named streams.

use std::ffi::{CString, c_char, c_void};
use std::net::SocketAddr;
use std::ptr;
use std::time::Duration;

use reeflow_sys as sys;

use crate::callback::{destroy, get, guard, into_user, reclaim};
use crate::engine::Engine;
use crate::stream::handle_drop;
use crate::{Result, borrowed, check, cstring, write_c};

/// Where and how the server listens; zero means the default.
#[derive(Clone, Debug)]
pub struct RtspConfig {
    /// Address to listen on, such as "0.0.0.0:8554"; port 0 picks one.
    pub bind: String,
    /// Connections at once; 0 gives 256.
    pub max_connections: u32,
    /// Connections at once from one address; 0 gives 32.
    pub max_per_address: u32,
    /// Each request before PLAY must come within this; zero gives 10 s.
    pub request_timeout: Duration,
}

impl Default for RtspConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:0".into(),
            max_connections: 0,
            max_per_address: 0,
            request_timeout: Duration::ZERO,
        }
    }
}

/// How a path may be read by a viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathAccess {
    /// Not served to this viewer: 404.
    NotServed,
    /// Served without authentication.
    Open,
    /// Served to the Digest users [`RtspHosts::password`] knows.
    Digest,
}

type AcceptFn = Box<dyn Fn(SocketAddr) -> bool + Send + Sync>;
type PathFn = Box<dyn Fn(&str, SocketAddr) -> PathAccess + Send + Sync>;
type PasswordFn = Box<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// The host's side of the server; each may be `None`.
#[derive(Default)]
pub struct RtspHosts {
    /// Whether to take a connection from a peer; called on the accept
    /// loop, so it must return at once. `None` takes every connection.
    pub accept: Option<AcceptFn>,
    /// How a path (a stream name) may be read by a peer; asked on every
    /// request but OPTIONS. `None` serves every named stream openly.
    pub path: Option<PathFn>,
    /// A Digest user's password for a path; `None` refuses the user.
    pub password: Option<PasswordFn>,
}

impl std::fmt::Debug for RtspHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RtspHosts")
            .field("accept", &self.accept.is_some())
            .field("path", &self.path.is_some())
            .field("password", &self.password.is_some())
            .finish()
    }
}

fn peer(p: *const c_char) -> Option<SocketAddr> {
    // SAFETY: the library passes a borrowed "ip:port" string.
    unsafe { borrowed(p) }.parse().ok()
}

unsafe extern "C" fn on_accept(user: *mut c_void, p: *const c_char) -> bool {
    // SAFETY: `user` is the server's hosts, alive through the call.
    let h = unsafe { get::<RtspHosts>(user) };
    match (&h.accept, peer(p)) {
        (Some(f), Some(addr)) => guard(false, || f(addr)),
        (Some(_), None) => false,
        (None, _) => true,
    }
}

unsafe extern "C" fn on_path(user: *mut c_void, path: *const c_char, p: *const c_char) -> u32 {
    // SAFETY: `user` is the server's hosts; `path` is borrowed for the call.
    let (h, path) = unsafe { (get::<RtspHosts>(user), borrowed(path)) };
    let access = match (&h.path, peer(p)) {
        (Some(f), Some(addr)) => guard(PathAccess::NotServed, || f(&path, addr)),
        (Some(_), None) => PathAccess::NotServed,
        (None, _) => PathAccess::Open,
    };
    match access {
        PathAccess::NotServed => sys::RF_PATH_NOT_SERVED,
        PathAccess::Open => sys::RF_PATH_OPEN,
        PathAccess::Digest => sys::RF_PATH_DIGEST,
    }
}

unsafe extern "C" fn on_password(
    user: *mut c_void,
    path: *const c_char,
    name: *const c_char,
    out: *mut c_char,
    cap: usize,
) -> bool {
    // SAFETY: `user` is the server's hosts; the strings are borrowed.
    let (h, path, name) = unsafe { (get::<RtspHosts>(user), borrowed(path), borrowed(name)) };
    let Some(f) = &h.password else { return false };
    match guard(None, || f(&path, &name)) {
        // SAFETY: the library gives `cap` writable bytes.
        Some(password) => unsafe { write_c(&password, out, cap) },
        None => false,
    }
}

/// A running RTSP server; dropping it stops listening, ends every
/// connection and waits for the host functions running.
pub struct RtspServer {
    raw: *mut sys::rf_rtsp_server,
}

impl RtspServer {
    /// Starts the server for the engine's named streams.
    pub fn serve(engine: &Engine, config: RtspConfig, hosts: RtspHosts) -> Result<Self> {
        let bind: CString = cstring(&config.bind)?;
        let c = sys::rf_rtsp_config {
            size: size_of::<sys::rf_rtsp_config>() as u32,
            bind: bind.as_ptr(),
            max_connections: config.max_connections,
            max_per_address: config.max_per_address,
            request_timeout_ms: u32::try_from(config.request_timeout.as_millis())
                .unwrap_or(u32::MAX),
        };
        let user = into_user(hosts);
        let h = sys::rf_rtsp_hosts {
            size: size_of::<sys::rf_rtsp_hosts>() as u32,
            accept: Some(on_accept),
            path: Some(on_path),
            password: Some(on_password),
            user,
            destroy: Some(destroy::<RtspHosts>),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: a live engine; `c` and `h` are sized and live through the
        // call; `user` is an `RtspHosts` that `destroy` frees.
        let r = check(unsafe { sys::rf_rtsp_serve(engine.raw, &c, &h, &mut raw) });
        if let Err(e) = r {
            // SAFETY: a failed call keeps `user`.
            unsafe { reclaim::<RtspHosts>(user) };
            return Err(e);
        }
        Ok(Self { raw })
    }

    /// The port the server listens on (the one picked, for port 0).
    pub fn port(&self) -> Result<u16> {
        let mut port = 0;
        // SAFETY: a live handle; `port` is writable.
        check(unsafe { sys::rf_rtsp_port(self.raw, &mut port) })?;
        Ok(port)
    }

    /// Ends every session on `path` now, for a path the host stopped
    /// serving (change what the path rule answers first). Returns how many.
    pub fn close_path(&self, path: &str) -> Result<u32> {
        let path = cstring(path)?;
        let mut n = 0;
        // SAFETY: a live handle and a C string; `n` is writable.
        check(unsafe { sys::rf_rtsp_close_path(self.raw, path.as_ptr(), &mut n) })?;
        Ok(n)
    }
}

handle_drop!(RtspServer, rf_rtsp_server_free);
