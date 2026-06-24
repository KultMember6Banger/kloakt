# Kloakt

Cloaked headless browser for AI agents. Rust/V8, 30MB memory, stealth TLS fingerprinting.

## Build

```bash
cargo build --release
cargo build --release --features stealth  # anti-detection + tracker blocking
```

Requires Rust 1.75+. First build takes ~5 min (V8 compiles from source, cached after).

Binary output: `target/release/kloakt`

## Architecture

Rust workspace with 6 crates:
- `obscura-dom` — DOM tree implementation
- `obscura-net` — HTTP client, TLS, cookie jar
- `obscura-browser` — page lifecycle, navigation, JS evaluation
- `obscura-cdp` — Chrome DevTools Protocol server
- `obscura-js` — V8 bindings via deno_core
- `obscura-cli` — CLI binary (kloakt): extract/fetch/scrape/serve/snapshot/screenshot/session/benchmark commands (CDP websocket client for sessions in `session.rs`)

The `extract` command runs a 3-phase pipeline: noise removal → text-density scoring → markdown conversion. SPA fallback pre-extracts meta/JSON-LD/noscript before DOM manipulation.

Persistent sessions: `kloakt serve` holds named `BrowserContext`s (the CDP `Session` domain in `obscura-cdp/src/domains/session.rs`); the `kloakt session` client (`obscura-cli/src/session.rs`) drives them over a websocket, persisting `~/.kloakt/sessions/<name>.json` so cookies + page/JS state survive across separate invocations. `snapshot` emits an accessibility/structure tree; `screenshot` delegates to system Chrome (no rasterizer in-tree).

## Key Commands

```bash
kloakt extract <URL> --json --main --max-chars 3000
kloakt fetch <URL> --dump markdown --eval "document.title"
kloakt serve --port 9222 --stealth
kloakt scrape url1 url2 --concurrency 10 --format json
kloakt snapshot <URL> --interactive            # accessibility/structure tree
kloakt screenshot <URL> --output shot.png      # real PNG via system Chrome
kloakt session open s --url <URL>              # then: nav/eval/text/snapshot/click/type/list/close
```

## Python API

```python
from kloakt import (
    extract, extract_fields, fetch, scrape, search, crawl,
    snapshot, screenshot, session_open, session_close,  # ...session_nav/_eval/_text/_click/_type
)
```

## MCP Server

`mcp_server.py` exposes 12 tools via stdio JSON-RPC: `kloakt_extract`, `kloakt_fetch`,
`kloakt_scrape`, `kloakt_search`, `kloakt_crawl`, `kloakt_snapshot`, `kloakt_screenshot`,
and `kloakt_session_{open,act,read,list,close}`.

## Code Style

- Rust: standard rustfmt, no clippy overrides
- JS evaluated in V8: ES5 compatible (no arrow functions, no const/let, no optional chaining in evaluated scripts). Use `var`, `function(){}`, `.indexOf()` instead of `.includes()`.
- Python wrappers: type hints, dataclasses, subprocess-based (no FFI).

## Testing

```bash
cargo test --workspace            # 112 unit/integration tests (default features; CI runs this)
```

The `stealth` feature is excluded from local/CI test runs (BoringSSL/`boring-sys2` won't
build in most environments); its tests are gated behind `#[cfg(feature = "stealth")]`.

Manual smoke checks against the three site types:

```bash
kloakt extract https://example.com --json          # basic HTML
kloakt extract https://hackerone.com/flickr --json  # SPA fallback
kloakt extract https://en.wikipedia.org/wiki/Web_scraping --main --max-chars 1000  # content capping
```
