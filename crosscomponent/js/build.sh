#!/usr/bin/env bash
# Builds the SDK into dist/ (wasm-bindgen CLI 0.2.130; override with WASM_BINDGEN), and
# what the tests need: the fixtures and a vendored WASI shim.
set -euo pipefail
cd "$(dirname "$0")"
WASM_BINDGEN=${WASM_BINDGEN:-wasm-bindgen}
SHIM_VERSION=0.32.0

cargo build --release --target wasm32-unknown-unknown
rm -rf dist
"$WASM_BINDGEN" --target web --out-dir dist target/wasm32-unknown-unknown/release/crosscomponent_js.wasm

(cd ../fixtures && cargo build --release --target wasm32-wasip2)
if [ ! -f test/vendor/preview2-shim/package.json ] || ! grep -q "\"version\": \"$SHIM_VERSION\"" test/vendor/preview2-shim/package.json; then
	rm -rf test/vendor && mkdir -p test/vendor
	(cd test/vendor && npm pack --silent "@bytecodealliance/preview2-shim@$SHIM_VERSION" >/dev/null && tar xzf ./*.tgz && mv package preview2-shim && rm ./*.tgz)
fi
