# CrossLog
Logging and printing that behaves the same on native platforms and WebAssembly.

```rust
use crosslog::{prelude::*, println};  // import println explicitly

crosslog::init(Level::Info);        // natively, RUST_LOG=debug overrides the first call
info!("loaded {} assets", 12);      // src/main.rs:4 [INFO] loaded 12 assets
crosslog::init(Level::Trace);       // call again to change the level
crosslog::init(LevelFilter::Off);   // silence logging
println!("always printed");         // console.log in the browser
```

In the browser, log records go to `console.error/warn/info/debug` so DevTools' level
filter works, and panics are routed to the console (feature `panic-hook`, on by default).
Natively, warnings and errors go to stderr, everything else to stdout.
