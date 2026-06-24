"""Kloakt — cloaked headless browser for AI agents.

Provides a clean API for AI agents to fetch, extract, and interact with web pages.
Requires the kloakt binary to be built and on PATH or at a known location.
"""

from __future__ import annotations

import json
import subprocess
import shutil
from collections import deque
from pathlib import Path
from dataclasses import dataclass
from urllib.parse import urljoin, urlparse

__version__ = "0.1.2"

BINARY_LOCATIONS = [
    Path.home() / ".cargo" / "bin" / "kloakt",
    Path(__file__).parent / "target" / "release" / "kloakt",
]


def _find_binary() -> str:
    found = shutil.which("kloakt")
    if found:
        return found
    for loc in BINARY_LOCATIONS:
        if loc.exists():
            return str(loc)
    raise FileNotFoundError(
        "kloakt binary not found. Build with: cd kloakt && cargo build --release --features stealth"
    )


@dataclass
class Page:
    url: str
    title: str
    content: str
    meta: dict
    elapsed_ms: int
    # Detected captcha / bot-wall type ("recaptcha", "cloudflare", ...) or None. Detection
    # only — signals the page is gated so the caller can back off, not bypass it.
    challenge: str | None = None


def extract(
    url: str,
    format: str = "markdown",
    main_only: bool = True,
    stealth: bool = False,
    selector: str | None = None,
    wait_until: str = "load",
    max_chars: int = 0,
    delay: int = 0,
    timeout: int = 30,
) -> Page:
    """Extract content from a URL.

    Args:
        url: page URL
        format: markdown, text, or links
        main_only: strip nav/header/footer
        stealth: enable anti-detection
        selector: wait for CSS selector before extracting
        wait_until: load, domcontentloaded, or networkidle0
        max_chars: truncate content to N chars (0 = unlimited)
        delay: extra ms to wait after load for async content
        timeout: seconds before giving up
    """
    cmd = [_find_binary(), "extract", "--format", format, "--json",
           "--wait-until", wait_until]
    if main_only:
        cmd.append("--main")
    if stealth:
        cmd.append("--stealth")
    if selector:
        cmd.extend(["--selector", selector])
    if max_chars > 0:
        cmd.extend(["--max-chars", str(max_chars)])
    if delay > 0:
        cmd.extend(["--delay", str(delay)])
    # `--` ends option parsing: a URL beginning with '-' can't be misread as a flag.
    cmd.extend(["--", url])

    result = subprocess.run(
        cmd, capture_output=True, text=True, timeout=timeout
    )

    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")

    data = json.loads(result.stdout)
    return Page(
        url=data["url"],
        title=data["title"],
        content=data["content"],
        meta=data.get("meta", {}),
        elapsed_ms=data.get("elapsed_ms", 0),
        challenge=data.get("challenge"),
    )


def extract_fields(
    url: str,
    schema: dict | str,
    stealth: bool = False,
    wait_until: str = "load",
    delay: int = 0,
    timeout: int = 30,
) -> dict:
    """Extract structured fields from a page via CSS selectors.

    Args:
        url: page URL
        schema: dict mapping field name -> selector spec. A spec is a CSS selector,
            optionally suffixed with `[]` (return all matches as a list) and/or `@attr`
            (return an attribute instead of text). e.g.
            {"title": "h1", "prices": ".price[]", "links": "a[]@href"}
        stealth: enable anti-detection
        wait_until: load, domcontentloaded, or networkidle0
        delay: extra ms to wait after load for async content
        timeout: seconds before giving up

    Returns: {"url": ..., "data": {field: value, ...}, "elapsed_ms": ...}
    """
    schema_json = json.dumps(schema) if isinstance(schema, dict) else schema
    cmd = [_find_binary(), "extract", "--wait-until", wait_until, "--schema", schema_json]
    if stealth:
        cmd.append("--stealth")
    if delay > 0:
        cmd.extend(["--delay", str(delay)])
    cmd.extend(["--", url])

    result = subprocess.run(
        cmd, capture_output=True, text=True, timeout=timeout
    )

    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")

    return json.loads(result.stdout)


def fetch(
    url: str,
    dump: str = "text",
    eval_js: str | None = None,
    stealth: bool = False,
    timeout: int = 30,
) -> str:
    """Low-level fetch — returns raw output as string."""
    cmd = [_find_binary(), "fetch", "--dump", dump, "--quiet"]
    if eval_js:
        cmd.extend(["--eval", eval_js])
    if stealth:
        cmd.append("--stealth")
    cmd.extend(["--", url])

    result = subprocess.run(
        cmd, capture_output=True, text=True, timeout=timeout
    )

    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")

    return result.stdout.strip()


def scrape(
    urls: list[str],
    eval_js: str | None = None,
    concurrency: int = 10,
    timeout: int = 60,
) -> list[dict]:
    """Parallel scrape multiple URLs."""
    cmd = [_find_binary(), "scrape",
           "--concurrency", str(concurrency),
           "--format", "json",
           "--timeout", str(timeout)]
    if eval_js:
        cmd.extend(["--eval", eval_js])
    # `--` ends option parsing: URLs beginning with '-' can't be misread as flags.
    cmd.extend(["--", *urls])

    result = subprocess.run(
        cmd, capture_output=True, text=True, timeout=timeout + 30
    )

    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")

    data = json.loads(result.stdout)
    return data.get("results", [])


def search(
    url: str,
    query: str | None = None,
    max_links: int = 50,
    same_domain: bool = False,
    stealth: bool = False,
    timeout: int = 30,
) -> list[dict]:
    """Extract outbound links from a page, optionally filtered by a query substring.

    A stateless discovery primitive: render the page, collect its anchors as
    absolute URLs paired with their anchor text, de-duplicate, and optionally
    keep only links whose text or URL contains `query`.

    Args:
        url: page URL
        query: case-insensitive substring to filter links by (matches text or URL)
        max_links: cap on the number of links returned
        same_domain: if True, drop links that leave the page's host
        stealth: enable anti-detection
        timeout: seconds before giving up

    Returns: list of {"url": absolute_url, "text": anchor_text}
    """
    # One structured pass over all <a> elements: hrefs and texts come back as
    # parallel lists (same selector, same node order), so we zip them by index.
    result = extract_fields(
        url,
        {"_hrefs": "a[]@href", "_texts": "a[]"},
        stealth=stealth,
        timeout=timeout,
    )
    data = result.get("data", {})
    hrefs = data.get("_hrefs") or []
    texts = data.get("_texts") or []
    base = result.get("url", url)
    host = urlparse(base).netloc
    q = query.lower() if query else None

    seen: set[str] = set()
    out: list[dict] = []
    for i, href in enumerate(hrefs):
        if not href:
            continue
        absu = urljoin(base, href)
        parsed = urlparse(absu)
        if parsed.scheme not in ("http", "https"):
            continue
        if same_domain and parsed.netloc != host:
            continue
        if absu in seen:
            continue
        text = (texts[i] if i < len(texts) else "") or ""
        text = text.strip()
        if q and q not in text.lower() and q not in absu.lower():
            continue
        seen.add(absu)
        out.append({"url": absu, "text": text})
        if len(out) >= max_links:
            break
    return out


def crawl(
    start_url: str,
    max_pages: int = 10,
    max_depth: int = 2,
    same_domain: bool = True,
    main_only: bool = True,
    stealth: bool = False,
    max_chars: int = 2000,
    timeout: int = 30,
) -> list[dict]:
    """Breadth-first crawl from a start URL, extracting clean content from each page.

    Budget-limited (`max_pages`) and depth-limited (`max_depth`) with cycle
    detection via a visited set. By default it stays on the start URL's host.

    Note: this is network-bound — each page costs one content extraction plus,
    when below max_depth, one link-discovery pass. Pages that error are recorded
    with an "error" field rather than aborting the crawl.

    Returns: list of {"url", "title", "depth", "content", "challenge"} dicts
    (or {"url", "depth", "error"} for pages that failed).
    """
    start_host = urlparse(start_url).netloc
    visited: set[str] = set()
    results: list[dict] = []
    queue: deque[tuple[str, int]] = deque([(start_url, 0)])

    while queue and len(results) < max_pages:
        cur, depth = queue.popleft()
        norm = cur.split("#")[0]
        if norm in visited:
            continue
        visited.add(norm)

        try:
            page = extract(
                cur,
                main_only=main_only,
                stealth=stealth,
                max_chars=max_chars,
                timeout=timeout,
            )
        except Exception as e:
            results.append({"url": cur, "depth": depth, "error": str(e)})
            continue

        results.append({
            "url": page.url,
            "title": page.title,
            "depth": depth,
            "content": page.content,
            "challenge": page.challenge,
        })

        if depth < max_depth and len(results) < max_pages:
            try:
                links = search(
                    cur, same_domain=same_domain, max_links=50,
                    stealth=stealth, timeout=timeout,
                )
            except Exception:
                links = []
            for link in links:
                nxt = link["url"].split("#")[0]
                if nxt in visited:
                    continue
                if same_domain and urlparse(nxt).netloc != start_host:
                    continue
                queue.append((nxt, depth + 1))
    return results


def snapshot(
    url: str,
    interactive: bool = False,
    max_nodes: int = 1500,
    stealth: bool = False,
    wait_until: str = "load",
    delay: int = 0,
    timeout: int = 30,
) -> dict:
    """Indexed accessibility/structure tree of a page — an agent-vision substitute.

    Returns {"url", "title", "count", "nodes": [...], "elapsed_ms"}, where each node
    is a compact dict: {i, tag, depth, vis, click?, role?, text?, type?, value?, href?, name?}.

    Args:
        url: page URL
        interactive: only return actionable elements (links, buttons, inputs, selects)
        max_nodes: cap on number of nodes emitted
        stealth: enable anti-detection
        wait_until: load, domcontentloaded, or networkidle0
        delay: extra ms to wait after load for async content
        timeout: seconds before giving up
    """
    cmd = [_find_binary(), "snapshot", "--wait-until", wait_until,
           "--max-nodes", str(max_nodes)]
    if interactive:
        cmd.append("--interactive")
    if stealth:
        cmd.append("--stealth")
    if delay > 0:
        cmd.extend(["--delay", str(delay)])
    cmd.extend(["--", url])

    result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")
    return json.loads(result.stdout)


def screenshot(
    url: str,
    output: str = "screenshot.png",
    width: int = 1280,
    height: int = 800,
    chrome: str | None = None,
    timeout: int = 60,
) -> dict:
    """Capture a real PNG by delegating to a locally-installed Chrome/Chromium.

    kloakt renders DOM+JS but has no rasterizer, so pixels come from a system browser.
    Raises RuntimeError if no Chrome is found (pass `chrome` or set KLOAKT_CHROME).

    Returns {"output", "width", "height", "renderer"}.
    """
    cmd = [_find_binary(), "screenshot", "--output", output,
           "--width", str(width), "--height", str(height)]
    if chrome:
        cmd.extend(["--chrome", chrome])
    cmd.extend(["--", url])

    result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")
    return json.loads(result.stdout)


# ---------------------------------------------------------------------------
# Persistent sessions
#
# A "session" is a named, long-lived browser context kept alive by a `kloakt
# serve` daemon. Cookies AND page/JS state persist across separate CLI calls,
# so an agent can open a session once and drive the same page over many turns.
# Each helper shells out to `kloakt session <sub>` and returns parsed JSON.
# ---------------------------------------------------------------------------


def _run_session(args: list[str], timeout: int = 60) -> dict:
    """Run `kloakt session <args>` and return parsed JSON stdout."""
    cmd = [_find_binary(), "session", *args]
    result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"kloakt failed: {result.stderr.strip()}")
    out = result.stdout.strip()
    if not out:
        return {}
    try:
        return json.loads(out)
    except json.JSONDecodeError:
        # `session text` prints raw text, not JSON.
        return {"text": out}


def _daemon_ready(port: int) -> bool:
    """True if a kloakt daemon answers /json/version on `port` (stdlib only)."""
    import urllib.request

    try:
        with urllib.request.urlopen(
            f"http://127.0.0.1:{port}/json/version", timeout=2
        ) as resp:
            return resp.status == 200
    except Exception:
        return False


def _ensure_daemon(port: int, timeout: float = 10.0) -> None:
    """Start a detached `kloakt serve --port <port>` if none is reachable.

    Polls /json/version until the daemon answers or `timeout` elapses. Uses only
    the stdlib so kloakt.py stays dependency-free.
    """
    import time

    if _daemon_ready(port):
        return

    devnull = subprocess.DEVNULL
    subprocess.Popen(
        [_find_binary(), "serve", "--port", str(port)],
        stdout=devnull,
        stderr=devnull,
        stdin=devnull,
        start_new_session=True,
    )

    deadline = time.time() + timeout
    while time.time() < deadline:
        if _daemon_ready(port):
            return
        time.sleep(0.2)
    raise RuntimeError(
        f"Started a kloakt daemon on port {port} but it never became ready."
    )


def session_open(name: str, url: str | None = None, port: int = 9222) -> dict:
    """Open (or reattach to) a named session, creating a page in it.

    If no daemon is reachable on `port`, one is auto-started as a detached
    background process. Returns {"name", "target_id", "url", "port"}.
    """
    _ensure_daemon(port)
    args = ["open", name, "--port", str(port)]
    if url:
        args.extend(["--url", url])
    return _run_session(args)


def session_nav(name: str, url: str) -> dict:
    """Navigate the session's page to a URL. Returns {"ok", "url"}."""
    return _run_session(["nav", name, url])


def session_eval(name: str, expression: str):
    """Evaluate a JS expression in the session's page; returns the JSON value."""
    return _run_session(["eval", name, expression])


def session_text(name: str) -> str:
    """Return document.body.innerText for the session's page."""
    return _run_session(["text", name]).get("text", "")


def session_snapshot(name: str, interactive: bool = False, max_nodes: int = 1500) -> dict:
    """Indexed accessibility/structure tree of the session's page.

    Returns {"url", "title", "count", "nodes": [...]}.
    """
    args = ["snapshot", name, "--max-nodes", str(max_nodes)]
    if interactive:
        args.append("--interactive")
    return _run_session(args)


def session_click(name: str, selector: str) -> dict:
    """Click the first element matching `selector`. Returns {"clicked": bool}."""
    return _run_session(["click", name, selector])


def session_type(name: str, selector: str, text: str) -> dict:
    """Set an element's value and fire input/change events. Returns {"ok": bool}."""
    return _run_session(["type", name, selector, text])


def session_list(port: int = 9222) -> dict:
    """List open sessions on the daemon. Returns {"sessions": [...]}."""
    return _run_session(["list", "--port", str(port)])


def session_close(name: str) -> dict:
    """Close the named session and delete local state. Returns {"ok": bool}."""
    return _run_session(["close", name])


if __name__ == "__main__":
    import sys
    url = sys.argv[1] if len(sys.argv) > 1 else "https://example.com"
    page = extract(url)
    print(f"Title: {page.title}")
    print(f"URL: {page.url}")
    print(f"Time: {page.elapsed_ms}ms")
    print(f"Content: {len(page.content)} chars")
    print()
    print(page.content[:500])
