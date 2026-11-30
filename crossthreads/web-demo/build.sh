#!/usr/bin/env bash
# Builds both variants: pkg-single (any toolchain) and pkg-threads (nightly, +atomics).
# Needs the wasm-bindgen CLI matching Cargo.toml's version (set WASM_BINDGEN to override)
# and, for the threaded build, `rustup component add rust-src --toolchain nightly`.
set -euo pipefail
cd "$(dirname "$0")"
WASM_BINDGEN=${WASM_BINDGEN:-wasm-bindgen}

cargo build --release --target wasm32-unknown-unknown
"$WASM_BINDGEN" --target web --out-dir pkg-single target/wasm32-unknown-unknown/release/web_demo.wasm

# Shared memory has to be requested from the linker explicitly, along with the TLS exports
# wasm-bindgen uses to set up each worker thread.
THREAD_FLAGS=(
	-C target-feature=+atomics,+bulk-memory,+mutable-globals
	-C link-arg=--shared-memory
	-C link-arg=--import-memory
	-C link-arg=--max-memory=1073741824
	-C link-arg=--export=__wasm_init_tls
	-C link-arg=--export=__tls_size
	-C link-arg=--export=__tls_align
	-C link-arg=--export=__tls_base
)
RUSTFLAGS="${THREAD_FLAGS[*]}" \
	cargo +nightly build --release --target wasm32-unknown-unknown \
	-Z build-std=panic_abort,std --target-dir target/threads
"$WASM_BINDGEN" --target web --out-dir pkg-threads target/threads/wasm32-unknown-unknown/release/web_demo.wasm
