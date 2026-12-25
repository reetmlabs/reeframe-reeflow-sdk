#!/usr/bin/env bash
# Runs the crates' fmt check, clippy and tests against a reeflow SDK
# release, then checks that reeflow-sys refuses a tampered one.
#
#   scripts/test.sh ARCHIVE PUBKEY
#
# ARCHIVE is a reeflow-sdk-X.Y.Z-TARGET.tar.xz with SHA256SUMS and
# SHA256SUMS.minisig beside it; PUBKEY is the minisign public key that
# signed SHA256SUMS. Needs tar, xz, sha256sum and python3.
set -euo pipefail
cd "$(dirname "$0")/.."
archive=$(realpath "${1:?usage: test.sh ARCHIVE PUBKEY}")
pub=$(realpath "${2:?usage: test.sh ARCHIVE PUBKEY}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

echo "== against the extracted SDK"
tar -C "$work" -xJf "$archive"
export REEFLOW_SDK_DIR=$(echo "$work"/reeflow-sdk-*)
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
unset REEFLOW_SDK_DIR

echo "== the archive as reeflow-sys verifies it"
export REEFLOW_SDK_ARCHIVE=$work/arc/$(basename "$archive")
mkdir -p "$work/arc"
cp "$archive" "$(dirname "$archive")/SHA256SUMS" "$(dirname "$archive")/SHA256SUMS.minisig" "$work/arc/"
REEFLOW_SDK_PUBKEY=$pub cargo test --locked -q -p reeflow-sys

# A well-formed minisign key that signed nothing here.
python3 -c 'import base64,os; print(base64.b64encode(b"Ed" + os.urandom(40)).decode())' > "$work/other.pub"
expect_refused() {
  # An empty key leaves REEFLOW_SDK_PUBKEY unset: the embedded key checks.
  if env ${1:+REEFLOW_SDK_PUBKEY=$1} cargo build --locked -q -p reeflow-sys 2> "$work/err"; then
    echo "reeflow-sys built from $2"; exit 1
  fi
  grep -q "$3" "$work/err" || { cat "$work/err"; echo "refused $2 for another reason"; exit 1; }
  echo "refused: $2"
}
expect_refused "$work/other.pub" "an archive checked with another key" "signature does not verify"
if ! cmp -s "$pub" reeflow-sdk.pub; then
  expect_refused "" "an archive not signed with the release key" "signature does not verify"
fi
echo "== a pin the archive does not match"
# A copy of the crates that pins another hash for this target. The pin
# holds an archive checked with the embedded release key, not one checked
# with REEFLOW_SDK_PUBKEY (another signer).
mkdir "$work/pinned"
cp -r Cargo.toml Cargo.lock rust-toolchain.toml reeflow-sdk.pub reeflow-sys reeflow "$work/pinned/"
host=$(rustc -vV | sed -n 's/^host: //p')
python3 - "$work/pinned/reeflow-sys/build.rs" "$host" <<'EOF'
import re, sys
path, host = sys.argv[1], sys.argv[2]
pin = 'const PINNED: &[(&str, &str)] = &[("%s", "%s")];' % (host, "0" * 64)
src, n = re.subn(r"const PINNED: &\[\(&str, &str\)\] = &\[.*?\];", pin, open(path).read(), flags=re.S)
assert n == 1, "no PINNED in build.rs"
open(path, "w").write(src)
EOF
# Its own build tree: in a shared one, cargo can take the builds below for
# these and skip their build script.
pinned_build() {
  CARGO_TARGET_DIR=$work/pinned/target cargo build --locked -q --manifest-path "$work/pinned/Cargo.toml" -p reeflow-sys
}
REEFLOW_SDK_PUBKEY=$pub pinned_build
echo "built: an archive from another signer, whatever the pin"
if cmp -s "$pub" reeflow-sdk.pub; then
  if pinned_build 2> "$work/err"; then
    echo "reeflow-sys built from an archive its pin does not match"; exit 1
  fi
  grep -q "this crate version pins" "$work/err" || { cat "$work/err"; echo "refused the unpinned archive for another reason"; exit 1; }
  echo "refused: an archive the pin does not match"
fi

cp "$work/arc/SHA256SUMS" "$work/SHA256SUMS.good"
# Always a different first digit, whatever the hash starts with.
sed -i -e 's/^0/1/' -e 't' -e 's/^./0/' "$work/arc/SHA256SUMS"
expect_refused "$pub" "changed SHA256SUMS" "signature does not verify"
cp "$work/SHA256SUMS.good" "$work/arc/SHA256SUMS"
echo extra >> "$REEFLOW_SDK_ARCHIVE"
expect_refused "$pub" "a changed archive" "SHA256SUMS says"
echo "== done"
