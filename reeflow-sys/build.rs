//! Finds libreeflow and tells cargo how to link it.
//!
//! ```text
//! (neither)                  the archive this crate version pins, with its
//!                            SHA256SUMS and signature, downloaded with curl
//!                            from the releases of
//!                            github.com/reetmlabs/reeframe-reeflow-sdk and
//!                            checked as REEFLOW_SDK_ARCHIVE is
//! REEFLOW_SDK_DIR=dir        an extracted SDK (lib/, include/), used as is
//! REEFLOW_SDK_ARCHIVE=file   a downloaded reeflow-sdk-*.tar.xz: SHA256SUMS
//!                            and SHA256SUMS.minisig beside it (or
//!                            REEFLOW_SDK_SUMS=file), the signature checked
//!                            with the release key, the archive's hash
//!                            checked against SHA256SUMS and (with the
//!                            release key) the hash this crate version
//!                            pins, then extracted to OUT_DIR
//! DOCS_RS                    nothing is linked
//! ```
//!
//! An archive's signature is checked against the release key embedded here
//! (the same as `reeflow-sdk.pub`), or `REEFLOW_SDK_PUBKEY` when set. The
//! pinned hash is for the release signed with the embedded key: a download
//! and an archive checked with the embedded key must match it, while an
//! archive checked with `REEFLOW_SDK_PUBKEY` comes from another signer and
//! is not held to it. Until the first release the crate pins no hash, so it
//! downloads nothing.
//! Offline and vendored builds set REEFLOW_SDK_ARCHIVE or REEFLOW_SDK_DIR.
//!
//! It sets `DEP_REEFLOW_LIB` (the directory holding libreeflow and the
//! FFmpeg libraries) and `DEP_REEFLOW_INCLUDE` for dependents' build
//! scripts: a host binary needs `-Wl,-rpath` to that directory, or a copy
//! of its `*.so.*` beside it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

/// The release signing key (minisign, base64), key id 3C1CB4F55358D043;
/// the second line of `reeflow-sdk.pub`.
const PUBLIC_KEY: &str = "RWRD0FhT9bQcPPgrgsqUvCiCHsAuk3w1VVuoeA7QNIIFuAHBmnjbJsLy";

/// Where the SDK's releases are, one tag `vX.Y.Z` each.
const RELEASES: &str = "https://github.com/reetmlabs/reeframe-reeflow-sdk/releases";

/// The SDK release this crate version wraps; downloaded once it is pinned.
const SDK_VERSION: &str = "0.5.0";

/// The SHA-256 of each platform's archive for the SDK version this crate
/// version wraps: (target, hex). Empty until the first release.
const PINNED: &[(&str, &str)] = &[(
    "x86_64-unknown-linux-gnu",
    "13c6ce5f1a635f57074c3f8354da8629811e76358dd76003e85ae94d24408965",
)];

/// The API version the bindings were generated for.
const API_MAJOR: u32 = 0;
const API_MINOR: u32 = 5;

fn main() {
    for var in [
        "REEFLOW_SDK_DIR",
        "REEFLOW_SDK_ARCHIVE",
        "REEFLOW_SDK_SUMS",
        "REEFLOW_SDK_PUBKEY",
        "DOCS_RS",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    if env::var_os("DOCS_RS").is_some() {
        return;
    }
    let sdk = match sdk_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("reeflow-sys: {e}");
            std::process::exit(1);
        }
    };
    let lib = sdk.join("lib");
    let include = sdk.join("include");
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=dylib=reeflow");
    println!("cargo:lib={}", lib.display());
    println!("cargo:include={}", include.display());
    // For the test that the bindings match the SDK's header.
    println!(
        "cargo:rustc-env=REEFLOW_SDK_HEADER={}",
        include.join("reeflow.h").display()
    );
    // This crate's own tests run from the build tree.
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath-link,{}", lib.display());
}

fn sdk_dir() -> Result<PathBuf, String> {
    if let Some(dir) = env::var_os("REEFLOW_SDK_DIR") {
        let dir = PathBuf::from(dir);
        println!(
            "cargo:rerun-if-changed={}",
            dir.join("include/reeflow.h").display()
        );
        check_sdk(&dir)?;
        return Ok(dir);
    }
    if let Some(archive) = env::var_os("REEFLOW_SDK_ARCHIVE") {
        let archive = PathBuf::from(archive);
        println!("cargo:rerun-if-changed={}", archive.display());
        verify(&archive, false)?;
        let dir = extract(&archive)?;
        check_sdk(&dir)?;
        return Ok(dir);
    }
    let target = env::var("TARGET").unwrap_or_default();
    if PINNED.iter().any(|(t, _)| *t == target) {
        let archive = download(&target)?;
        verify(&archive, true)?;
        let dir = extract(&archive)?;
        check_sdk(&dir)?;
        return Ok(dir);
    }
    Err(format!(
        "no SDK: this crate version pins no release for {target} yet. Set \
         REEFLOW_SDK_DIR to an extracted reeflow SDK, or REEFLOW_SDK_ARCHIVE to a \
         reeflow-sdk archive from {RELEASES} (with SHA256SUMS and SHA256SUMS.minisig \
         beside it)"
    ))
}

/// Downloads the pinned archive, SHA256SUMS and its signature into OUT_DIR.
fn download(target: &str) -> Result<PathBuf, String> {
    let dir =
        PathBuf::from(env::var("OUT_DIR").map_err(|_| "OUT_DIR is not set")?).join("download");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let archive = format!("reeflow-sdk-{SDK_VERSION}-{target}.tar.xz");
    for name in [archive.as_str(), "SHA256SUMS", "SHA256SUMS.minisig"] {
        let url = format!("{RELEASES}/download/v{SDK_VERSION}/{name}");
        let status = Command::new("curl")
            .args(["-fsSL", "--retry", "3", "-o"])
            .arg(dir.join(name))
            .arg(&url)
            .status()
            .map_err(|e| format!("cannot run curl to download {url}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "could not download {url}; for an offline build set REEFLOW_SDK_ARCHIVE"
            ));
        }
    }
    Ok(dir.join(archive))
}

/// The archive is the one SHA256SUMS names, SHA256SUMS is signed by the
/// release key, and the hash is the pinned one when this version pins one
/// and the archive is the release's: `downloaded`, or checked with the
/// embedded key.
fn verify(archive: &Path, downloaded: bool) -> Result<(), String> {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("REEFLOW_SDK_ARCHIVE has no file name")?;
    let sums_path = env::var_os("REEFLOW_SDK_SUMS")
        .map(PathBuf::from)
        .unwrap_or_else(|| archive.with_file_name("SHA256SUMS"));
    let sums = read(&sums_path)?;
    let mut sig_path = sums_path.clone().into_os_string();
    sig_path.push(".minisig");
    let sig = String::from_utf8(read(Path::new(&sig_path))?)
        .map_err(|_| "SHA256SUMS.minisig is not text".to_string())?;
    let other_key = env::var_os("REEFLOW_SDK_PUBKEY");
    let pin = downloaded || other_key.is_none();
    let key = match other_key {
        Some(path) => {
            let text = String::from_utf8(read(Path::new(&path))?)
                .map_err(|_| "REEFLOW_SDK_PUBKEY is not text".to_string())?;
            minisign_verify::PublicKey::decode(&text)
                .or_else(|_| minisign_verify::PublicKey::from_base64(text.trim()))
                .map_err(|e| format!("REEFLOW_SDK_PUBKEY: {e}"))?
        }
        None => minisign_verify::PublicKey::from_base64(PUBLIC_KEY)
            .map_err(|e| format!("embedded key: {e}"))?,
    };
    let signature =
        minisign_verify::Signature::decode(&sig).map_err(|e| format!("SHA256SUMS.minisig: {e}"))?;
    key.verify(&sums, &signature, false)
        .map_err(|e| format!("SHA256SUMS signature does not verify: {e}"))?;
    let sums = String::from_utf8(sums).map_err(|_| "SHA256SUMS is not text".to_string())?;
    let listed = expected(&sums, name).ok_or(format!("SHA256SUMS does not list {name}"))?;
    let actual = sha256(&read(archive)?);
    if actual != listed {
        return Err(format!(
            "{name}: SHA-256 {actual}, SHA256SUMS says {listed}"
        ));
    }
    let target = env::var("TARGET").unwrap_or_default();
    if pin
        && let Some((_, pinned)) = PINNED.iter().find(|(t, _)| *t == target)
        && actual != *pinned
    {
        return Err(format!(
            "{name}: SHA-256 {actual}, this crate version pins {pinned}"
        ));
    }
    Ok(())
}

/// The hash `sums` lists for `name` (`sha256sum` lines).
fn expected(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then(|| hash.to_ascii_lowercase())
    })
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn extract(archive: &Path) -> Result<PathBuf, String> {
    let out = PathBuf::from(env::var("OUT_DIR").map_err(|_| "OUT_DIR is not set")?).join("sdk");
    let _ = fs::remove_dir_all(&out);
    fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let status = Command::new("tar")
        .arg("-xJf")
        .arg(archive)
        .arg("-C")
        .arg(&out)
        .status()
        .map_err(|e| format!("cannot run tar: {e}"))?;
    if !status.success() {
        return Err(format!("tar could not extract {}", archive.display()));
    }
    // One top-level folder, reeflow-sdk-X.Y.Z.
    let mut dirs = fs::read_dir(&out)
        .map_err(|e| format!("{}: {e}", out.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir());
    match (dirs.next(), dirs.next()) {
        (Some(dir), None) => Ok(dir),
        _ => Err(format!(
            "{} does not hold one SDK folder",
            archive.display()
        )),
    }
}

/// The SDK has the library and a header of the API these bindings expect.
fn check_sdk(dir: &Path) -> Result<(), String> {
    if !dir.join("lib/libreeflow.so").exists() {
        return Err(format!("{} has no lib/libreeflow.so", dir.display()));
    }
    let header = String::from_utf8(read(&dir.join("include/reeflow.h"))?)
        .map_err(|_| "reeflow.h is not text".to_string())?;
    let define = |name: &str| {
        header.lines().find_map(|l| {
            l.strip_prefix("#define ")?
                .strip_prefix(name)?
                .strip_prefix(' ')?
                .trim()
                .parse::<u32>()
                .ok()
        })
    };
    match (
        define("RF_API_VERSION_MAJOR"),
        define("RF_API_VERSION_MINOR"),
    ) {
        (Some(API_MAJOR), Some(API_MINOR)) => Ok(()),
        (major, minor) => Err(format!(
            "the SDK's reeflow.h is API {major:?}.{minor:?}; these bindings are \
             {API_MAJOR}.{API_MINOR}"
        )),
    }
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}
