# Call benchmark

Times calls from one component to another in Chromium: `bench-consumer` calling
`bench-provider` (fixtures), with values of several shapes and sizes.

- **linked:** both loaded into one `Runtime`, linked by crosscomponent (jco's JS glue).
- **composed** (when `bench_composed.wasm` exists): composed ahead of time into one
  component, so calls go through wasmtime's fused adapters (FACT), as jco transpiles them.

```bash
(cd ../../fixtures && cargo build --release --target wasm32-wasip2)
```

```bash
R=../../fixtures/target/wasm32-wasip2/release
cargo run --release --manifest-path compose/Cargo.toml -- $R/bench_provider.wasm $R/bench_consumer.wasm $R/bench_composed.wasm
```

```bash
../build.sh && node run.mjs
```

See DESIGN.md, "Calls between components in browsers", for results.
