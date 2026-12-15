#!/bin/sh
# Build BadTerm for the web into dist/web/badterm-<version>/: static files
# to put on a web server as they are. Needs only Rust and its wasm32-wasip1
# target (rustup target add wasm32-wasip1).
set -eu
cd "$(dirname "$0")/../.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
out="dist/web/badterm-$version"
# SIMD: every browser with the rest of what BadTerm needs has it.
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+simd128 -C strip=symbols" \
  cargo build --locked --release -p badterm-web --target wasm32-wasip1
target=${CARGO_TARGET_DIR:-target}
rm -rf "$out"
mkdir -p "$out"
cp crates/badterm-web/js/*.js LICENSE "$out/"
cp "$target/wasm32-wasip1/release/badterm_web.wasm" "$out/badterm.wasm"
echo "$out: $(du -sh "$out" | cut -f1), badterm.wasm $(gzip -9c "$out/badterm.wasm" | wc -c) bytes gzipped"
