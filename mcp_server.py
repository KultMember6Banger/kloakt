"""Kloakt MCP server — exposes cloaked headless browser tools to AI agents.

Implements the Model Context Protocol (stdio JSON-RPC) so Claude Code subagents can
call kloakt as native tools: extract/fetch/scrape/search/crawl, snapshot, screenshot,
and persistent browser sessions (session open/act/read/list/close).

Usage:
    python3 mcp_server.py

Add to .mcp.json or claude settings:
    "kloakt": {
        "command": "python3",
        "args": ["/path/to/kloakt/mcp_server.py"]
    }
"""

import json
import sys
from kloakt import (
    extract, extract_fields, fetch, scrape, search, crawl, snapshot, screenshot,
    session_open, session_nav, session_eval, session_text, session_snapshot,
    session_click, session_type, session_list, session_close,
    __version__,
)


TOOLS = [
    {
        "name": "kloakt_extract",
        "description": (
            "Extract clean markdown content from a web page using a headless browser "
            "with full JavaScript rendering. Strips nav/header/footer by default. "
            "Returns structured data: title, URL, markdown content, meta tags, timing. "
            "Use this instead of WebFetch when you need JS-rendered content or clean markdown."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to extract content from",
                },
                "main_only": {
                    "type": "boolean",
                    "description": "Strip nav/header/footer/sidebar (default: true)",
                    "default": True,
                },
                "format": {
                    "type": "string",
                    "enum": ["markdown", "text", "links"],
                    "description": "Output format (default: markdown)",
                    "default": "markdown",
                },
                "stealth": {
                    "type": "boolean",
                    "description": "Enable anti-detection mode",
                    "default": False,
                },
                "wait_until": {
                    "type": "string",
                    "enum": ["load", "domcontentloaded", "networkidle0"],
                    "description": "When to consider page loaded (default: load)",
                    "default": "load",
                },
                "selector": {
                    "type": "string",
                    "description": "CSS selector to wait for before extracting",
                },
                "max_chars": {
                    "type": "integer",
                    "description": "Truncate content to N characters (0 = unlimited, default: 0)",
                    "default": 0,
                },
                "delay": {
                    "type": "integer",
                    "description": "Extra milliseconds to wait after load for async content (default: 0)",
                    "default": 0,
                },
                "schema": {
                    "type": "object",
                    "additionalProperties": {"type": "string"},
                    "description": (
                        "Optional. Extract structured fields instead of markdown. An object mapping "
                        "field name -> CSS selector. Suffix a selector with [] to return all matches "
                        "as a list, and with @attr to return an attribute instead of text. "
                        'e.g. {"title":"h1","prices":".price[]","links":"a[]@href"}. '
                        "When given, returns {url, data:{...}, elapsed_ms}."
                    ),
                },
            },
            "required": ["url"],
        },
    },
    {
        "name": "kloakt_fetch",
        "description": (
            "Low-level page fetch with JS rendering. Returns raw output as string. "
            "Supports HTML dump, text dump, link extraction, or arbitrary JS evaluation."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The URL to fetch",
                },
                "dump": {
                    "type": "string",
                    "enum": ["html", "text", "links", "markdown"],
                    "description": "Output format (default: text)",
                    "default": "text",
                },
                "eval_js": {
                    "type": "string",
                    "description": "JavaScript expression to evaluate on the page",
                },
                "stealth": {
                    "type": "boolean",
                    "description": "Enable anti-detection mode",
                    "default": False,
                },
            },
            "required": ["url"],
        },
    },
    {
        "name": "kloakt_scrape",
        "description": (
            "Scrape many URLs in parallel with one call. Each URL is rendered with full "
            "JS, then returned as a result object. Far faster than calling kloakt_extract "
            "in a loop. Use when you already have a known list of pages to pull."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "urls": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "List of URLs to scrape in parallel",
                },
                "eval_js": {
                    "type": "string",
                    "description": "Optional JS expression evaluated on each page",
                },
                "concurrency": {
                    "type": "integer",
                    "description": "Max concurrent fetches (default: 10)",
                    "default": 10,
                },
            },
            "required": ["urls"],
        },
    },
    {
        "name": "kloakt_search",
        "description": (
            "Discover outbound links on a page. Renders the page, returns its anchors as "
            "absolute URLs paired with anchor text, optionally filtered by a query "
            "substring and/or restricted to the same domain. Use to find where to go next "
            "before extracting, e.g. locate article links on an index page."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Page URL to pull links from"},
                "query": {
                    "type": "string",
                    "description": "Case-insensitive substring to filter links (matches URL or text)",
                },
                "max_links": {
                    "type": "integer",
                    "description": "Max links to return (default: 50)",
                    "default": 50,
                },
                "same_domain": {
                    "type": "boolean",
                    "description": "Only return links on the page's own host (default: false)",
                    "default": False,
                },
                "stealth": {
                    "type": "boolean",
                    "description": "Enable anti-detection mode",
                    "default": False,
                },
            },
            "required": ["url"],
        },
    },
    {
        "name": "kloakt_crawl",
        "description": (
            "Breadth-first crawl from a start URL, returning clean content for each page "
            "visited. Budget-limited (max_pages) and depth-limited (max_depth), stays on "
            "the start domain by default, with cycle detection. Use to gather a small "
            "section of a site in one call. Network-bound — keep max_pages modest."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "start_url": {"type": "string", "description": "Where to begin crawling"},
                "max_pages": {
                    "type": "integer",
                    "description": "Hard cap on pages to fetch (default: 10)",
                    "default": 10,
                },
                "max_depth": {
                    "type": "integer",
                    "description": "Max link-hops from the start URL (default: 2)",
                    "default": 2,
                },
                "same_domain": {
                    "type": "boolean",
                    "description": "Restrict crawl to the start URL's host (default: true)",
                    "default": True,
                },
                "max_chars": {
                    "type": "integer",
                    "description": "Truncate each page's content to N chars (default: 2000)",
                    "default": 2000,
                },
                "stealth": {
                    "type": "boolean",
                    "description": "Enable anti-detection mode",
                    "default": False,
                },
            },
            "required": ["start_url"],
        },
    },
    {
        "name": "kloakt_snapshot",
        "description": (
            "Get an indexed accessibility/structure tree of a page — an agent-vision "
            "substitute when you can't see pixels. Returns compact nodes (index, tag, depth, "
            "visible, clickable, role, text, input type/value, href, label). Use to understand "
            "page layout and decide what to act on; pass interactive=true to get only the "
            "actionable elements (links, buttons, inputs)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Page URL to snapshot"},
                "interactive": {
                    "type": "boolean",
                    "description": "Only return actionable elements (default: false)",
                    "default": False,
                },
                "max_nodes": {
                    "type": "integer",
                    "description": "Cap on nodes emitted (default: 1500)",
                    "default": 1500,
                },
                "stealth": {
                    "type": "boolean",
                    "description": "Enable anti-detection mode",
                    "default": False,
                },
                "delay": {
                    "type": "integer",
                    "description": "Extra ms to wait after load for async content (default: 0)",
                    "default": 0,
                },
            },
            "required": ["url"],
        },
    },
    {
        "name": "kloakt_screenshot",
        "description": (
            "Capture a real PNG screenshot of a page. kloakt has no rasterizer, so this "
            "delegates to a locally-installed Chrome/Chromium/Edge; it errors clearly if none "
            "is found. For structure without pixels, prefer kloakt_snapshot (always available)."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "url": {"type": "string", "description": "Page URL to screenshot"},
                "output": {
                    "type": "string",
                    "description": "Output PNG path (default: screenshot.png)",
                    "default": "screenshot.png",
                },
                "width": {"type": "integer", "description": "Viewport width (default: 1280)", "default": 1280},
                "height": {"type": "integer", "description": "Viewport height (default: 800)", "default": 800},
                "chrome": {
                    "type": "string",
                    "description": "Path to a Chrome/Chromium/Edge binary (overrides auto-detect)",
                },
            },
            "required": ["url"],
        },
    },
    {
        "name": "kloakt_session_open",
        "description": (
            "Open (or reattach to) a persistent, named browser session. Unlike the "
            "stateless tools, a session keeps its cookies AND its page/JS/DOM state "
            "alive across separate calls, so you can log in once and keep driving the "
            "same page over many turns. A background daemon is auto-started if needed. "
            "Use this to begin a multi-step interaction; follow with kloakt_session_act / "
            "kloakt_session_read, and kloakt_session_close when done."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Session name (your handle for it)"},
                "url": {"type": "string", "description": "Optional URL to open the page at"},
                "port": {
                    "type": "integer",
                    "description": "Daemon port (default: 9222)",
                    "default": 9222,
                },
            },
            "required": ["name"],
        },
    },
    {
        "name": "kloakt_session_act",
        "description": (
            "Act on a persistent session's page. One tool multiplexes four actions via "
            "`action`: 'navigate' (go to url), 'click' (click a CSS selector), 'type' "
            "(set an input's value) or 'eval' (run a JS expression). State persists, so "
            "this is how you drive a session opened with kloakt_session_open."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Session name"},
                "action": {
                    "type": "string",
                    "enum": ["navigate", "click", "type", "eval"],
                    "description": "What to do",
                },
                "url": {"type": "string", "description": "For action=navigate: the URL"},
                "selector": {
                    "type": "string",
                    "description": "For action=click/type: CSS selector of the target element",
                },
                "value": {
                    "type": "string",
                    "description": "For action=type: the text to set on the element",
                },
                "expression": {
                    "type": "string",
                    "description": "For action=eval: the JS expression to evaluate",
                },
            },
            "required": ["name", "action"],
        },
    },
    {
        "name": "kloakt_session_read",
        "description": (
            "Read the current state of a persistent session's page without changing it. "
            "mode='text' returns document.body.innerText; mode='snapshot' returns an "
            "indexed accessibility/structure tree (pass interactive=true for only the "
            "actionable elements). Use to observe what the page looks like now."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Session name"},
                "mode": {
                    "type": "string",
                    "enum": ["text", "snapshot"],
                    "description": "What to read (default: text)",
                    "default": "text",
                },
                "interactive": {
                    "type": "boolean",
                    "description": "For mode=snapshot: only return actionable elements (default: false)",
                    "default": False,
                },
            },
            "required": ["name"],
        },
    },
    {
        "name": "kloakt_session_list",
        "description": "List the names of all open persistent sessions on the daemon.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "port": {
                    "type": "integer",
                    "description": "Daemon port (default: 9222)",
                    "default": 9222,
                },
            },
        },
    },
    {
        "name": "kloakt_session_close",
        "description": (
            "Close a persistent session, dropping its pages and cookies. Call this when "
            "you are done with a session opened by kloakt_session_open to free resources."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "Session name to close"},
            },
            "required": ["name"],
        },
    },
]


def handle_request(request: dict) -> dict:
    method = request.get("method", "")
    req_id = request.get("id")
    params = request.get("params", {})

    if method == "initialize":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {
                    "name": "kloakt",
                    "version": __version__,
                },
            },
        }

    if method == "notifications/initialized":
        return None

    if method == "tools/list":
        return {
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"tools": TOOLS},
        }

    if method == "tools/call":
        tool_name = params.get("name", "")
        args = params.get("arguments", {})

        try:
            if tool_name == "kloakt_extract":
                schema = args.get("schema")
                if schema:
                    # Structured field extraction.
                    result = extract_fields(
                        url=args["url"],
                        schema=schema,
                        stealth=args.get("stealth", False),
                        wait_until=args.get("wait_until", "load"),
                        delay=args.get("delay", 0),
                    )
                    content = json.dumps(result, indent=2)
                else:
                    page = extract(
                        url=args["url"],
                        format=args.get("format", "markdown"),
                        main_only=args.get("main_only", True),
                        stealth=args.get("stealth", False),
                        wait_until=args.get("wait_until", "load"),
                        selector=args.get("selector"),
                        max_chars=args.get("max_chars", 0),
                        delay=args.get("delay", 0),
                    )
                    content = json.dumps({
                        "url": page.url,
                        "title": page.title,
                        "content": page.content,
                        "meta": page.meta,
                        "challenge": page.challenge,
                        "elapsed_ms": page.elapsed_ms,
                    }, indent=2)
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": content}],
                    },
                }

            elif tool_name == "kloakt_fetch":
                result = fetch(
                    url=args["url"],
                    dump=args.get("dump", "text"),
                    eval_js=args.get("eval_js"),
                    stealth=args.get("stealth", False),
                )
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": result}],
                    },
                }

            elif tool_name == "kloakt_scrape":
                results = scrape(
                    urls=args["urls"],
                    eval_js=args.get("eval_js"),
                    concurrency=args.get("concurrency", 10),
                )
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(results, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_search":
                links = search(
                    url=args["url"],
                    query=args.get("query"),
                    max_links=args.get("max_links", 50),
                    same_domain=args.get("same_domain", False),
                    stealth=args.get("stealth", False),
                )
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(links, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_crawl":
                pages = crawl(
                    start_url=args["start_url"],
                    max_pages=args.get("max_pages", 10),
                    max_depth=args.get("max_depth", 2),
                    same_domain=args.get("same_domain", True),
                    max_chars=args.get("max_chars", 2000),
                    stealth=args.get("stealth", False),
                )
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(pages, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_session_open":
                result = session_open(
                    name=args["name"],
                    url=args.get("url"),
                    port=args.get("port", 9222),
                )
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(result, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_session_act":
                action = args.get("action", "")
                if action == "navigate":
                    result = session_nav(args["name"], args["url"])
                elif action == "click":
                    result = session_click(args["name"], args["selector"])
                elif action == "type":
                    result = session_type(args["name"], args["selector"], args.get("value", ""))
                elif action == "eval":
                    result = session_eval(args["name"], args["expression"])
                else:
                    raise ValueError(f"Unknown action: {action!r}")
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(result, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_session_read":
                mode = args.get("mode", "text")
                if mode == "text":
                    text = session_text(args["name"])
                else:
                    snap = session_snapshot(
                        args["name"],
                        interactive=args.get("interactive", False),
                    )
                    text = json.dumps(snap, indent=2)
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": text}],
                    },
                }

            elif tool_name == "kloakt_session_list":
                result = session_list(port=args.get("port", 9222))
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(result, indent=2)}],
                    },
                }

            elif tool_name == "kloakt_session_close":
                result = session_close(args["name"])
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": json.dumps(result, indent=2)}],
                    },
                }

            else:
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Unknown tool: {tool_name}"},
                }

        except Exception as e:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "content": [{"type": "text", "text": f"Error: {e}"}],
                    "isError": True,
                },
            }

    if method == "ping":
        return {"jsonrpc": "2.0", "id": req_id, "result": {}}

    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": -32601, "message": f"Unknown method: {method}"},
    }


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue

        try:
            request = json.loads(line)
        except json.JSONDecodeError:
            continue

        response = handle_request(request)
        if response is not None:
            sys.stdout.write(json.dumps(response) + "\n")
            sys.stdout.flush()


if __name__ == "__main__":
    main()
