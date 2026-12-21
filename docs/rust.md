# Rust variant

`rust/` holds the same shim as `ssd_cache_shim.py`, written in Rust (crate `ssd-cache-shim`). It reads the same `.env` keys,
serves the same HTTP surface (`/shim/status`, `/shim/flush`, `/shim/reconcile`, everything else proxied) and reads and writes
the same `ssd-cache-index.json`, with the same conversation keys, file names and model stamp. Either variant can take over a
`SLOT_SAVE_DIR` the other one filled. Run one of them per llama-server, never both.

Status: written as a port of the Python modules and covered by its own tests; not yet run against a live llama-server.

## Build

Needs a Rust toolchain (cargo). The first build downloads the dependencies from crates.io.

```sh
cd rust
cargo build --release      # binary: rust/target/release/ssd-cache-shim
cargo test                 # unit tests plus end-to-end tests against a mock llama-server on loopback
```

## Run

```sh
rust/target/release/ssd-cache-shim --env /path/to/.env   # run
rust/target/release/ssd-cache-shim --env /path/to/.env --status
rust/target/release/ssd-cache-shim --env /path/to/.env --flush
rust/target/release/ssd-cache-shim --env /path/to/.env --reconcile
```

Without `--env` the binary reads `.env` in the directory the executable is in. The keys are the ones in
[configuration.md](configuration.md). The launchers (`start-shim.*`, `stop-shim.*`) and the units in `deploy/` start the
Python variant.

## Layout

```text
rust/Cargo.toml
rust/src/main.rs          entry point: wiring, background tasks
rust/src/args.rs          CLI flags
rust/src/admin.rs         --status / --flush / --reconcile against a running shim
rust/src/shutdown.rs      SIGINT / SIGTERM
rust/src/config.rs        .env parsing, Cfg
rust/src/httpclient.rs    the one outbound HTTP client
rust/src/upstream.rs      llama-server control calls (/props, /slots/N?action=save|restore)
rust/src/openwebui.rs     Open WebUI chat-exists check
rust/src/store.rs         SSD index and age/size enforcement
rust/src/slots.rs         slot table and victim choice
rust/src/keys.rs          conversation keys (headers, metadata, hash fallback)
rust/src/engine.rs        policy: acquire/release, saves, restores, reconcile
rust/src/server.rs        HTTP front (proxy + /shim/* admin endpoints)
rust/src/server_tests.rs  end-to-end tests against a mock llama-server
rust/src/shimlog.rs       logging
rust/src/clock.rs         wall-clock seconds
rust/src/digest.rs        truncated SHA-1 hex (hash keys, model stamp)
rust/src/pycompat.rs      text forms that must match the Python variant
```

## Differences from ssd_cache_shim.py

- Seeds for new chats (`SEED_NEW_CHATS`, `SEED_MIN_CHARS`, `seed.py`, `seeding.py`) exist only in the Python variant. The Rust
  variant ignores both keys and treats a `seed` entry in the index as an ordinary file under the age and size limits; it does
  not delete a seed when the chat it was written from is deleted.
- Responses are not sent with `Connection: close`; client connections are kept alive. Every proxied response is sent with
  chunked transfer encoding, without a `Content-Length`. The connection to llama-server is still one per request.
- Requests are handled as async tasks on a thread pool, not one thread per connection.
- A slot is released when the reply ends or the client disconnects, through a guard that is dropped with the response.
- `POST /shim/reconcile` answers 500 with `{"error": ...}` when the sweep is refused (rejected Open WebUI key, unexpected
  status). The Python variant closes the connection without an answer.
- The default `.env` is the one next to the executable, where Python uses the one next to the script.
- The body with `id_slot` added is written compactly and non-ASCII text as UTF-8, where Python writes `, ` and `: `
  separators and `\uXXXX` escapes. Key order is kept in both.
- A request body sent with chunked transfer encoding is read and forwarded. Python reads only a body with `Content-Length`.
- Hash keys (clients without a chat id) match the Python variant when the system prompt and first user turn (or `prompt`)
  are plain strings. For content given as a list or object (images, multi-part text, a token list) the two variants compute
  different hashes, so such a conversation saved by one is not found by the other and ages out.
- Strict JSON only: a request body containing `NaN`, `Infinity` or a lone UTF-16 surrogate escape (`"\ud83d"` without its
  pair) is not parsed, where Python's parser accepts it. Such a request is forwarded without `id_slot`, so llama-server picks
  the slot itself and may overwrite a slot the shim believes holds another conversation.
- The request path and query pass through a URL parser before they are forwarded: dot segments are resolved
  (`/v1/../health` becomes `/health`) and some characters in the query are percent-encoded. Python forwards the path byte
  for byte. None of llama-server's own paths are changed by this.
- An index file that exists but cannot be read, or whose JSON is not the expected shape, stops the shim at startup with
  nothing deleted. (An index that is not JSON at all starts empty in both variants.)
- A negative slot number in `MODEL_SLOTS` is refused when the config is read, not after llama-server answers.
- TLS for an `https://` `OPENWEBUI_URL` uses rustls with the system's root certificates.
