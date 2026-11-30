# Coding style

How to write code, docs, tests and commits in this style. It comes from crosslib: small
Rust crates that give one API on native platforms and in the browser. The rules apply to
any project. Rust-specific notes are marked as such.

## Principles

- **Small, focused units.** Each crate or module has one job, stated in its first line.
  Grow by adding units, not features to an existing one.
- **One API everywhere.** When a project targets several platforms or backends, callers
  write the same code for all of them. Keep the differences inside, and document them
  where the API is.
- **Thin layers over good dependencies.** Re-export proven building blocks rather than
  wrapping or rewriting them (crossthreads re-exports `async-lock` and `async-channel`).
  Add only the glue that's actually missing.
- **Secure and minimal by default.** Defaults grant nothing; callers opt in. Example: a
  sandbox config whose `Default` has no filesystem, network or env access.
- **Never claim what you don't do.** If a backend can't enforce or support something, say
  so in the docs and the error, rather than silently ignoring it. "Native only for now" is
  fine; quietly doing nothing is not.
- **Simple over clever.** Prefer the obvious structure. Abstract only when there's a second
  real use.

## API design

- Design the signature for the most constrained platform, then apply it everywhere. If any
  backend needs `async`, the API is `async` on all of them. If one needs `Send` bounds,
  every backend has them, so code that compiles on one compiles on all.
- Make that portability checkable. A compile-time test is enough:

  ```rust
  /// Compile-time check that `fetch` stays `Send` on every target.
  #[allow(dead_code)]
  fn fetch_is_send() {
  	fn send<T: Send>(_: &T) {}
  	send(&fetch(""));
  }
  ```
- Name things for what the caller wants (`spawn`, `fetch`, `load`, `unload`), not for how
  they work.
- Give one obvious way to do each thing, plus a variant when needed (`load` /
  `load_with(config)`, `unload` / `unload_with_dependents`).
- Return early. Make the refusal case explicit (`Err(InUse { dependents })`) rather than
  doing something surprising.
- Use opaque handle types (`ComponentId`, `ResourceType`) instead of bare integers.

## Errors

- **One error enum per crate.** Each variant has a doc comment saying when it happens, and
  carries the data needed to act on it:

  ```rust
  #[derive(Debug)]
  pub enum Error {
  	/// Reading a local file failed.
  	Io(std::io::Error),
  	/// The server answered with a non-2xx status code.
  	Status(u16),
  	/// The request could not be completed (DNS, connection, CORS, ...).
  	Network(String),
  }
  ```
- **Implement the standard traits by hand:** `Display` with short lowercase messages
  (`"http status {code}"`), `std::error::Error` with `source()` where there is one, and
  `From` for errors that `?` converts. Don't pull in an error-derive crate for this.
- **Add context when converting:** who and what, as in `format!("{name}: {e}")`. Errors
  should read well when printed bare.
- **Keep errors specific through layers.** If an error crosses another system and comes
  back (a host function's error passing through a guest trap), recover the original
  variant rather than reporting a generic wrapper.
- **Panic only for programmer errors.** Prefix the message with the crate name:
  `panic!("crossthreads: the task was dropped before it finished")`.

## Code layout

- **Per-platform backends** are separate files with the same function set, chosen in one
  place (Rust):

  ```rust
  #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
  #[path = "native.rs"]
  mod backend;

  #[cfg(all(target_family = "wasm", target_os = "unknown"))]
  #[path = "web.rs"]
  mod backend;
  ```

  `lib.rs` holds the public types, docs and shared logic. Backends hold only what differs.
  Use one spelling of each `cfg` condition throughout.
- **Order inside a file:** module doc, `mod`/`use`, constants, public types and their
  impls, then private helpers. Helpers go below the code that calls them.
- **Glue in another language** (for example JS for wasm) lives in a small file next to its
  caller. Give it one function per job, each with a doc comment, and keep the logic on the
  Rust side.
- **Workarounds for upstream bugs** get their own small module. Its doc comment says what
  the bug is, why the fix is safe, and how it's tested.

## Formatting (Rust)

- Tabs for indentation. Lines up to about 120 characters.
- Edition 2024 idioms: `let ... else`, `if let` chains, `is_none_or`, inline format args
  (`"{name}"`).
- Group imports into nested `use std::{collections::BTreeMap, sync::{Arc, Mutex}};` blocks,
  with std, external crates and `crate::` together in one group.
- Keep functions short. Pull out a helper or a small struct (`Mover`, `HostCtx`) once a
  function juggles several concerns or takes many arguments.
- Clippy clean on every target. Fix lints; don't silence them unless there's a reason,
  and then write the reason down.

## Comments and doc comments

- **Every public item has a doc comment.** The first sentence says what it does, in plain
  words, from the caller's side: "Runs `f` on the thread pool." Then add what the caller
  must know: platform differences, panics, ownership, cost.
- **Put platform differences in the doc comment** of the item they affect: "Natively ...
  In the browser ...".
- **Module docs (`//!`)** are one line saying what the module is for, then a pointer to
  `DESIGN.md` for the trade-offs.
- **Comments explain why, not what.** Keep them short and next to the code they explain:

  ```rust
  pending::<()>().await; // handle dropped: detached, never cancelled
  ```
- **When code does something surprising** (a lock that isn't `std::sync::Mutex`, leaking a
  closure on purpose), add one sentence on why.
- **No commented-out code, TODO lists or changelogs in comments.**

## Docs files

Each crate has a `README.md` and, once it has real trade-offs, a `DESIGN.md`.

**README.md** is short:
1. Title, then one sentence saying what it is.
2. One code example that shows the whole API in use, with short trailing comments on what
   each line does.
3. A few short paragraphs on platform differences and setup.
4. A pointer to `DESIGN.md`.

**DESIGN.md** records how it works and why:
1. One paragraph on what it is, then a table of backends (or modes): when each is chosen
   and its status.
2. An API summary as a code block, one item per line with a trailing comment.
3. **Constraints that shape it:** a numbered list of the facts that force the design ("The
   browser main thread can never block").
4. One section per backend or subsystem: bullets, each starting with a bold lead-in when
   there are several.
5. **Known limits:** honest and specific, each with a bold lead-in where useful, including
   what is untested.
6. **Tests:** how to run them, and what's verified where: "Verified natively (19 tests)
   and in Chromium. Not yet tested in Firefox or Safari."
7. **Roadmap:** a numbered list, with ✅ for what's done and one line of "Next:" per item.

Update the docs in the same change as the code. Record measured numbers (bundle size,
test counts), not guesses.

## Configuration and dependencies

- **Comment anything non-obvious** in `Cargo.toml` (or the equivalent): why a dependency
  exists, why a version is pinned, why a feature is off by default:

  ```toml
  # Not default: pulls in wasmtime natively.
  crosscomponent = ["dep:crosscomponent"]
  # Must match the wasm-bindgen CLI version used by build.sh.
  wasm-bindgen = "=0.2.130"
  ```
- Put target-specific dependencies in their own sections. Disable default features
  you don't need.
- Heavy or niche features are off by default.
- Pin exact versions only where tooling must match. Elsewhere use semver ranges.
- Prefer pure-Rust dependencies that work on every target over platform-specific ones.

## Testing

- **Test in the real environments.** If it runs in a browser, test it in a headless
  browser, not only natively. Every target the README claims gets a test run.
- **Share scenarios across backends.** Write each scenario once, as a function that returns
  `Result<(), String>` instead of panicking (so one failure doesn't abort a browser run),
  and call it from each backend's harness. Use small `ensure!`/`ok!` macros that record
  `file:line`.
- **Build fixtures from source in the repo.** Tests build them on first use, with a clear
  message when a toolchain piece is missing.
- **Harnesses report one line per check** (`ok name` / `FAIL name: message`) and exit
  non-zero on failure.
- **Check that the harness catches failures.** Break an expectation once and see it fail.
- **Name tests as behaviour,** in snake_case: `fuel_stops_runaway_guest`,
  `components_link_and_unload`, `host_errors_propagate`.
- **Count side effects, not just results.** For example, verify every resource is dropped
  exactly once (live counts back to zero, no double drops).
- **A test that needs something unusual** (a GC flag, a long run) says so in its doc
  comment, and fails clearly when that's missing.

## Working process

- **Verify before building.** Read the dependency's source in the local registry or
  vendored copy to confirm an API exists and behaves as assumed. Inspect generated output
  (glue code, transpiled files) rather than guessing its conventions.
- **Spike risky decisions** before committing to them. Measure what matters, such as size
  and speed, and write the numbers down.
- **Build in vertical slices.** Get one path fully working and tested on every backend,
  commit, then add the next feature.
- **When an upstream bug blocks you,** confirm it in the source, work around it as
  narrowly as possible, test the workaround, document it, and mention it so it can be
  reported upstream.
- **Report outcomes plainly:** what works, how it was verified, what's still missing.

## Commits

- **Subject:** `crate: imperative summary`, lowercase after the colon, no trailing period.
  `crosscomponent: enforce fuel and memory limits in browsers`.
- **Body:** wrapped near 72 columns. Say what changed and why in plain prose; split into
  short paragraphs per platform or part. End with what was added to the tests and where
  they pass.
- **One logical change per commit,** with code, tests and docs together.
