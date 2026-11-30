# crosscomponent-transpile

Transpiles WebAssembly components to JavaScript and core modules for
[crosscomponent](../README.md) in browsers, with jco's Rust core (js-component-bindgen).

crosscomponent uses it to transpile components as they're loaded in a browser (its
`transpiler` feature, on by default). That's most of crosscomponent's browser size. To
ship a smaller build, transpile ahead of time instead and load the result like the
component:

```sh
crosscomponent-transpile mod.wasm mod.ccj      # or crosscomponent_transpile::pretranspile(&bytes)
```

```toml
crosscomponent = { version = "0.1", default-features = false, features = ["bindgen"] }
```

Without the transpiler, crosscomponent's browser test harness is 3.2 MB of wasm rather than
10.2 MB (0.6 MB rather than 1.8 MB gzipped). Natively, load the component itself.
