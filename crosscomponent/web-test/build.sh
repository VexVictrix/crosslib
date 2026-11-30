#!/usr/bin/env bash
# Builds the fixtures and their pre-transpiled forms, the test harness with and without the
# transpiler (pkg/, pkg-lean/; wasm-bindgen CLI 0.2.130 required, override with
# WASM_BINDGEN), and vendors @bytecodealliance/preview2-shim so tests run offline.
set -euo pipefail
cd "$(dirname "$0")"
WASM_BINDGEN=${WASM_BINDGEN:-wasm-bindgen}
SHIM_VERSION=0.32.0
CM_RUNTIME_VERSION=0.0.3

(cd ../fixtures && cargo build --release --target wasm32-wasip2)
(cd ../.. && cargo build -q -p crosscomponent-pretranspile)
mkdir -p ../fixtures/target/pretranspiled
for f in ../fixtures/target/wasm32-wasip2/release/*.wasm; do
	../../target/debug/crosscomponent-pretranspile "$f" "../fixtures/target/pretranspiled/$(basename "$f")"
done

cargo build --release --target wasm32-unknown-unknown --no-default-features
"$WASM_BINDGEN" --target web --out-dir pkg-lean target/wasm32-unknown-unknown/release/web_test.wasm
cargo build --release --target wasm32-unknown-unknown
"$WASM_BINDGEN" --target web --out-dir pkg target/wasm32-unknown-unknown/release/web_test.wasm
for p in pkg pkg-lean; do
	echo "$p: $(wc -c < $p/web_test_bg.wasm) bytes, $(gzip -9c $p/web_test_bg.wasm | wc -c) gzipped"
done

if [ ! -f vendor/preview2-shim/package.json ] || ! grep -q "\"version\": \"$SHIM_VERSION\"" vendor/preview2-shim/package.json; then
	rm -rf vendor && mkdir -p vendor
	(cd vendor && npm pack --silent "@bytecodealliance/preview2-shim@$SHIM_VERSION" >/dev/null && tar xzf ./*.tgz && mv package preview2-shim && rm ./*.tgz)
fi

if [ ! -f vendor/jco-cm-runtime/package.json ] || ! grep -q "\"version\": \"$CM_RUNTIME_VERSION\"" vendor/jco-cm-runtime/package.json; then
	rm -rf vendor/jco-cm-runtime && mkdir -p vendor/cmrt
	(cd vendor/cmrt && npm pack --silent "@bytecodealliance/jco-cm-runtime@$CM_RUNTIME_VERSION" >/dev/null && tar xzf ./*.tgz && mv package ../jco-cm-runtime)
	rm -rf vendor/cmrt
fi
