#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
out=browser/extension/runtime
export CARGO_TARGET_DIR="$PWD/target/trails"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_OPT_LEVEL=0
# Unoptimized Dialog reconciliation exceeds the default 1 MiB WASM stack.
cargo rustc --locked -p tonk-ui --bin worker --target wasm32-unknown-unknown -- -C link-arg=-zstack-size=16777216
stage=$(mktemp -d "$CARGO_TARGET_DIR/runtime.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
wasm-bindgen --target web --no-typescript --out-dir "$stage" "$CARGO_TARGET_DIR/wasm32-unknown-unknown/debug/worker.wasm"
mkdir -p browser/extension/library
mkdir -p browser/extension/fonts
cp rust/tonk-ui/assets/in-agent/fonts/* browser/extension/fonts/
cp -R rust/tonk-core/assets/library/. browser/extension/library/
node --experimental-default-type=module browser/publish-runtime.mjs "$stage" "$out"
