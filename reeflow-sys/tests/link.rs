//! The bindings link against the SDK's library and match its header.

use std::ffi::CStr;

use sha2::{Digest, Sha256};

#[test]
fn the_bindings_were_generated_from_the_sdk_header() {
    let header = std::fs::read(env!("REEFLOW_SDK_HEADER")).expect("the SDK's reeflow.h");
    let sum: String = Sha256::digest(&header)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        sum,
        reeflow_sys::HEADER_SHA256,
        "reeflow.h changed: run generate.sh"
    );
}

#[test]
fn the_library_answers_with_the_header_api_version() {
    // SAFETY: no arguments; the result is a number.
    let api = unsafe { reeflow_sys::rf_api_version() };
    assert_eq!(api, reeflow_sys::RF_API_VERSION);
    // SAFETY: a static NUL-terminated string, never freed.
    let version = unsafe { CStr::from_ptr(reeflow_sys::rf_version()) };
    assert!(version.to_str().unwrap().starts_with("0.5."), "{version:?}");
}

#[test]
fn a_failed_call_sets_the_last_error() {
    let mut out = std::ptr::null_mut();
    // SAFETY: a NULL config is refused before anything is read.
    let status = unsafe { reeflow_sys::rf_engine_new(std::ptr::null(), &mut out) };
    assert_eq!(status, reeflow_sys::RF_E_INVALID_ARG);
    assert!(out.is_null());
    // SAFETY: a NUL-terminated string owned by the library.
    let message = unsafe { CStr::from_ptr(reeflow_sys::rf_last_error()) };
    assert!(!message.to_bytes().is_empty());
}
