//! The engine: one per process.

use std::ffi::{CString, c_char, c_void};
use std::ptr;

use reeflow_sys as sys;

use crate::callback::{get, guard};
use crate::{Error, Result, borrowed, check, check_api, cstring};

/// How much the engine logs, from fewest to most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// Nothing.
    Off,
    /// Errors.
    Error,
    /// Warnings and errors.
    Warn,
    /// The default.
    #[default]
    Info,
    /// Detail for debugging.
    Debug,
    /// Everything.
    Trace,
}

impl LogLevel {
    fn raw(self) -> u32 {
        match self {
            Self::Off => sys::RF_LOG_OFF,
            Self::Error => sys::RF_LOG_ERROR,
            Self::Warn => sys::RF_LOG_WARN,
            Self::Info => sys::RF_LOG_INFO,
            Self::Debug => sys::RF_LOG_DEBUG,
            Self::Trace => sys::RF_LOG_TRACE,
        }
    }

    fn from_raw(level: u32) -> Self {
        match level {
            sys::RF_LOG_ERROR => Self::Error,
            sys::RF_LOG_WARN => Self::Warn,
            sys::RF_LOG_INFO => Self::Info,
            sys::RF_LOG_DEBUG => Self::Debug,
            sys::RF_LOG_TRACE => Self::Trace,
            _ => Self::Off,
        }
    }
}

type LogFn = Box<dyn Fn(LogLevel, &str, &str) + Send + Sync>;

/// How to start the engine; the defaults suit one host.
#[derive(Default)]
pub struct EngineConfig {
    /// Threads that run streams and servers; 0 gives 1, at most 64.
    pub worker_threads: u32,
    /// Threads that decode for feeds and snapshots; 0 gives 2.
    pub decode_threads: u32,
    /// The most detailed level passed to `log`.
    pub log_level: LogLevel,
    /// Where log lines go: level, where from, message. `None` drops them.
    pub log: Option<LogFn>,
    /// A DRM render node for feeds that ask for hardware decoding.
    pub vaapi_device: Option<String>,
}

impl std::fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineConfig")
            .field("worker_threads", &self.worker_threads)
            .field("decode_threads", &self.decode_threads)
            .field("log_level", &self.log_level)
            .field("log", &self.log.is_some())
            .field("vaapi_device", &self.vaapi_device)
            .finish()
    }
}

/// The running engine. Dropping it stops everything (waiting up to 5 s);
/// see [`Engine::close`] to learn whether that worked.
pub struct Engine {
    pub(crate) raw: *mut sys::rf_engine,
    /// The log closure, used by the library until `rf_engine_free` returns.
    log: Option<*mut LogFn>,
}

// SAFETY: the C interface may be called from any thread, and an engine
// handle may be used from several at once.
unsafe impl Send for Engine {}
// SAFETY: as above.
unsafe impl Sync for Engine {}

unsafe extern "C" fn on_log(
    user: *mut c_void,
    level: u32,
    target: *const c_char,
    message: *const c_char,
) {
    // SAFETY: `user` is the engine's log box, alive until the engine is
    // freed; the strings are borrowed for the call.
    let (log, target, message) =
        unsafe { (get::<LogFn>(user), borrowed(target), borrowed(message)) };
    guard((), || log(LogLevel::from_raw(level), &target, &message));
}

impl Engine {
    /// Starts the engine, after checking the library's API version.
    /// Another engine in the process gives [`crate::ErrorKind::Busy`].
    pub fn new(config: EngineConfig) -> Result<Self> {
        check_api()?;
        let device: Option<CString> = config.vaapi_device.as_deref().map(cstring).transpose()?;
        let log = config.log.map(|f| Box::into_raw(Box::new(f)));
        let c = sys::rf_engine_config {
            size: size_of::<sys::rf_engine_config>() as u32,
            worker_threads: config.worker_threads,
            log: log.map(|_| on_log as unsafe extern "C" fn(_, _, _, _)),
            log_data: log.map_or(ptr::null_mut(), |p| p.cast()),
            log_level: config.log_level.raw(),
            decode_threads: config.decode_threads,
            vaapi_device: device.as_ref().map_or(ptr::null(), |d| d.as_ptr()),
        };
        let mut raw = ptr::null_mut();
        // SAFETY: `c` is sized and lives through the call; `raw` is writable.
        let result = check(unsafe { sys::rf_engine_new(&c, &mut raw) });
        if let Err(e) = result {
            if let Some(p) = log {
                // SAFETY: the library refused the engine and never took it.
                drop(unsafe { Box::from_raw(p) });
            }
            return Err(e);
        }
        Ok(Self { raw, log })
    }

    /// Stops everything and waits up to 5 s for the engine's threads.
    /// Refused from a callback or an engine thread; then the engine still
    /// runs and comes back with the error, to be closed from a host thread.
    pub fn close(mut self) -> std::result::Result<(), (Error, Engine)> {
        match self.free() {
            Ok(()) => Ok(()),
            Err(e) => Err((e, self)),
        }
    }

    fn free(&mut self) -> Result<()> {
        if self.raw.is_null() {
            return Ok(());
        }
        // SAFETY: a live handle, freed once (cleared below on success).
        check(unsafe { sys::rf_engine_free(self.raw) })?;
        self.raw = ptr::null_mut();
        if let Some(p) = self.log.take() {
            // SAFETY: `rf_engine_free` returned, so the library no longer
            // uses the log closure.
            drop(unsafe { Box::from_raw(p) });
        }
        Ok(())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.free().is_err() {
            // Dropped on an engine thread: the engine keeps running and its
            // log closure stays alive; both are leaked.
            self.log = None;
        }
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}
