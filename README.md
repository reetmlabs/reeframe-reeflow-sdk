# reeflow SDK

reeflow is a video engine for camera systems. It pulls camera streams over
RTSP, serves them again over RTSP and WebRTC, records them, and hands the
host taps of the encoded video and decoded pictures. It also exports,
clips and encodes MP4 files (transcode, overlay, merge). It ships as a
prebuilt, signed Linux library with a C interface, `libreeflow`.

This repository holds:

- the SDK releases (on the Releases page): the library, its header, the
  third-party notices and the FFmpeg sources it was built from;
- the Rust crates for hosts written in Rust:

| Crate | What it is |
|---|---|
| `reeflow-sys` | Raw bindings to `reeflow.h`, and the build script that finds, verifies and links libreeflow |
| `reeflow` | The safe layer: `Engine`, `Stream` (hold, tap, feed, snapshot, viewers), `RtspServer` (RTSPS by default: a self-signed or the host's certificate, with its fingerprint for viewers to pin; plain RTSP when asked), `Recorder`, `WebRtc` (with live viewing events for the host's log, the host's own `ctl` requests and replies, and its announced addresses changed while it runs); MP4 files (`mp4_inspect`, `mp4_export`, `mp4_write_clip`, `encode_files`), `encode_image`, and `TestCamera` and `TestViewer` (a WebRTC client) for host tests |

The crates are not on crates.io yet.

H.264 encoding (`rf_encode_files`) runs on a GPU encoder (VA-API or NVENC)
when one opens, else on Cisco's OpenH264, which the SDK never ships: the
host downloads Cisco's binary and names it with `rf_openh264_set_path` or
the `REEFLOW_OPENH264` variable. AV1 encoding needs nothing extra.

## What a release contains

Each release `vX.Y.Z` has:

- `reeflow-sdk-X.Y.Z-x86_64-unknown-linux-gnu.tar.xz`:
  - `lib/`: `libreeflow.so.*` and the libraries it loads beside it (FFmpeg
    under the LGPL, libopus, SVT-AV1, libva);
  - `include/reeflow.h`;
  - `LICENSE` (the SDK licence), `NOTICE`, `THIRD_PARTY.md`, `LICENSES/`;
- `ffmpeg-sources-X.Y.Z.tar.xz`: the complete sources of the LGPL libraries
  as built, with the build script;
- `SHA256SUMS` and `SHA256SUMS.minisig`, its minisign signature.

Check a download before you use it:

```sh
minisign -Vm SHA256SUMS -p reeflow-sdk.pub
sha256sum -c --ignore-missing SHA256SUMS
```

The release key will be published here with the first release.

**Platform.** Linux x86_64 with glibc (Debian 12 or newer); aarch64 comes
later. The host needs `libdrm.so.2` (Debian's `libdrm2`). GPU decoding and
encoding also need a VA driver, such as Intel's `intel-media-va-driver`;
without one, reeflow decodes and encodes in software.

## Building a Rust host

Until the crates are on crates.io, depend on a tag of this repository:

```toml
[dependencies]
reeflow = { git = "https://github.com/reetmlabs/reeframe-reeflow-sdk", tag = "vX.Y.Z" }
```

`reeflow-sys`'s build script finds the SDK in one of three ways:

1. `REEFLOW_SDK_DIR=/path/to/reeflow-sdk-X.Y.Z`: an extracted SDK, used as it is.
2. `REEFLOW_SDK_ARCHIVE=/path/to/reeflow-sdk-X.Y.Z-TARGET.tar.xz`, with
   `SHA256SUMS` and `SHA256SUMS.minisig` beside it (or `REEFLOW_SDK_SUMS`
   naming the sums file). Before it extracts the archive, the build checks
   the signature against the release key, the archive's hash against
   `SHA256SUMS`, and the hash the crate version pins.
3. Neither set: it downloads the archive the crate version pins, with its
   sums and signature, from this repository's releases (with `curl`) and
   checks it the same way.

The release key is `reeflow-sdk.pub` (key id 3C1CB4F55358D043), embedded in
reeflow-sys. `REEFLOW_SDK_PUBKEY=file` checks an archive against another
key instead. Until the first release, a crate version pins no hash, so it
downloads nothing.

**Offline and vendored builds.** Keep the archive, `SHA256SUMS` and
`SHA256SUMS.minisig` in your own repository or mirror, and point
`REEFLOW_SDK_ARCHIVE` at the archive. The build then needs no network, and
the archive is still verified. `cargo vendor` works as usual for the crates
themselves.

**Running the host.** The build script sets `DEP_REEFLOW_LIB`, the
directory holding libreeflow and the libraries beside it. Either add
`-Wl,-rpath` to that directory in your build script, as
`reeflow/build.rs` does for this crate's tests, or copy
`$DEP_REEFLOW_LIB/*.so.*` beside your binary in your package. libreeflow
finds the other libraries in its own directory.

**Documentation.** `DOCS_RS=1 cargo doc --open` builds the docs without an
SDK.

## Building a C host

```sh
cc host.c -I"$SDK/include" -L"$SDK/lib" -lreeflow -Wl,-rpath,"$SDK/lib" -o host
```

`reeflow.h` documents every call.

## Tests

CI runs fmt, clippy, the docs and a licence check of the crates'
dependencies, and tests the crates against the latest release once there is
one. To run the tests against a release yourself:

```sh
scripts/test.sh reeflow-sdk-X.Y.Z-TARGET.tar.xz reeflow-sdk.pub
```

It runs the tests against the extracted SDK, then checks that `reeflow-sys`
refuses an archive checked with another key, a changed `SHA256SUMS` and a
changed archive.

`reeflow-sys/generate.sh` regenerates the bindings from a new release's
header.

## Licences

- The crates in this repository: MIT OR Apache-2.0, at your option
  (`LICENSE-MIT`, `LICENSE-APACHE`).
- The prebuilt SDK: the SDK licence in each release archive, with the
  third-party licences beside it. `LICENSE-SDK.md` is that licence.
- `NOTICE`: notices for the SDK library.
