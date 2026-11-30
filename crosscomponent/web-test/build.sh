#!/usr/bin/env bash
# Builds the fixtures, the test harness (wasm-bindgen CLI 0.2.130 required; override with
# WASM_BINDGEN) and vendors @bytecodealliance/preview2-shim so tests run offline.
set -euo pipefail
cd "$(dirname "$0")"
WASM_BINDGEN=${WASM_BINDGEN:-wasm-bindgen}
SHIM_VERSION=0.32.0
CM_RUNTIME_VERSION=0.0.3

(cd ../fixtures && cargo build --release --target wasm32-wasip2)
cargo build --release --target wasm32-unknown-unknown
"$WASM_BINDGEN" --target web --out-dir pkg target/wasm32-unknown-unknown/release/web_test.wasm

if [ ! -f vendor/preview2-shim/package.json ] || ! grep -q "\"version\": \"$SHIM_VERSION\"" vendor/preview2-shim/package.json; then
	rm -rf vendor && mkdir -p vendor
	(cd vendor && npm pack --silent "@bytecodealliance/preview2-shim@$SHIM_VERSION" >/dev/null && tar xzf ./*.tgz && mv package preview2-shim && rm ./*.tgz)
fi

if [ ! -f vendor/jco-cm-runtime/package.json ] || ! grep -q "\"version\": \"$CM_RUNTIME_VERSION\"" vendor/jco-cm-runtime/package.json; then
	rm -rf vendor/jco-cm-runtime && mkdir -p vendor/cmrt
	(cd vendor/cmrt && npm pack --silent "@bytecodealliance/jco-cm-runtime@$CM_RUNTIME_VERSION" >/dev/null && tar xzf ./*.tgz && mv package ../jco-cm-runtime)
	rm -rf vendor/cmrt
fi
