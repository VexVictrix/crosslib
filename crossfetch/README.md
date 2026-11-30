# CrossFetch
CrossFetch fetches files as bytes on both native and WebAssembly platforms.

```rust
let bytes: Vec<u8> = crossfetch::fetch("assets/level1.bin").await?;
let text: String = crossfetch::fetch_string("https://example.com/data.json").await?;
```

| Input                    | Native                 | Browser                         |
|--------------------------|------------------------|---------------------------------|
| `http://`, `https://`    | downloaded (reqwest)   | global `fetch`                  |
| relative path            | read from disk         | resolved against the page URL (also in crossthreads workers) |
| `file://` URL            | read from disk         | not supported by browsers       |

Non-2xx responses are returned as `Error::Status(code)`. Works in web workers as well as pages,
and the returned futures are `Send` everywhere, so they can run on a crossthreads pool. In the
browser the request runs on the event loop of the thread that first polls the future.
Native HTTP requires a Tokio runtime (reqwest).
