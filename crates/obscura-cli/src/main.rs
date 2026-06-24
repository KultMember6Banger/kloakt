mod session;

use std::sync::Arc;
use std::time::Instant;

use clap::{Parser, Subcommand};
use obscura_browser::{BrowserContext, Page};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command as TokioCommand;
use tokio::time::{timeout, Duration};

#[derive(Parser)]
#[command(name = "kloakt", about = "Kloakt - Cloaked headless browser for AI agents")]
struct Args {
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Option<Command>,

    #[arg(short, long, default_value_t = 9222)]
    port: u16,

    #[arg(long)]
    proxy: Option<String>,

    #[arg(long, global = true, help = "Respect robots.txt — refuse to fetch disallowed paths")]
    obey_robots: bool,

    #[arg(long, global = true, help = "Allow fetching private/internal/loopback hosts (disables SSRF guard; off by default)")]
    allow_private: bool,

    #[arg(long)]
    user_agent: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        #[arg(short, long, default_value_t = 9222)]
        port: u16,

        #[arg(long)]
        proxy: Option<String>,

        #[arg(long)]
        user_agent: Option<String>,

        #[arg(long)]
        stealth: bool,

        #[arg(long, default_value_t = 1)]
        workers: u16,
    },

    Fetch {
        url: String,

        #[arg(long, default_value = "html")]
        dump: DumpFormat,

        #[arg(long)]
        selector: Option<String>,

        #[arg(long, default_value_t = 5)]
        wait: u64,

        #[arg(long, default_value = "load")]
        wait_until: String,

        #[arg(long)]
        user_agent: Option<String>,

        #[arg(long)]
        stealth: bool,

        #[arg(long, short)]
        eval: Option<String>,

        #[arg(long, short)]
        quiet: bool,
    },

    Scrape {
        urls: Vec<String>,

        #[arg(long, short)]
        eval: Option<String>,

        #[arg(long, default_value_t = 10)]
        concurrency: usize,

        #[arg(long, default_value = "json")]
        format: String,

        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },

    Extract {
        url: String,

        #[arg(long, default_value = "markdown")]
        format: ExtractFormat,

        #[arg(long)]
        selector: Option<String>,

        #[arg(long, default_value_t = 10)]
        wait: u64,

        #[arg(long, default_value = "load")]
        wait_until: String,

        #[arg(long)]
        stealth: bool,

        #[arg(long)]
        json: bool,

        #[arg(long)]
        main: bool,

        #[arg(long, help = "Truncate content to N characters (0 = unlimited)")]
        max_chars: Option<usize>,

        #[arg(long, default_value_t = 0, help = "Extra milliseconds to wait after page load for async content")]
        delay: u64,

        #[arg(long, help = r#"Extract structured fields as JSON. A JSON object mapping field -> CSS selector. Suffix a selector with [] for all matches, and with @attr for an attribute. e.g. '{"title":"h1","price":".price","links":"a[]@href"}'"#)]
        schema: Option<String>,

        #[arg(long, value_name = "FILE", help = "Write captured network activity to a HAR file")]
        har: Option<String>,

        #[arg(long, default_value_t = 0, value_name = "SECS", help = "Cache the result on disk and reuse it for this many seconds (0 = no cache)")]
        cache_ttl: u64,
    },

    /// Measure load performance for one or more URLs (time, requests, bytes, DOM size).
    Benchmark {
        urls: Vec<String>,

        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..), help = "Runs per URL (reports the average)")]
        runs: u64,

        #[arg(long, help = "Emit JSON instead of a table")]
        json: bool,

        #[arg(long, default_value = "load", help = "load, domcontentloaded, or networkidle0")]
        wait_until: String,
    },

    /// Emit an indexed accessibility/structure tree of the page — an agent-vision
    /// substitute (tags, text, roles, what's clickable/input, visibility). Always JSON.
    Snapshot {
        url: String,

        #[arg(long, default_value_t = 10)]
        wait: u64,

        #[arg(long, default_value = "load")]
        wait_until: String,

        #[arg(long)]
        stealth: bool,

        #[arg(long, default_value_t = 0, help = "Extra milliseconds to wait after page load for async content")]
        delay: u64,

        #[arg(long, help = "Only emit interactive elements (links, buttons, inputs, selects)")]
        interactive: bool,

        #[arg(long, default_value_t = 1500, help = "Maximum number of nodes to emit")]
        max_nodes: usize,
    },

    /// Capture a real PNG screenshot by delegating to a locally-installed Chrome/Chromium.
    /// kloakt renders DOM+JS but has no rasterizer, so pixels come from system Chrome.
    Screenshot {
        url: String,

        #[arg(long, short, default_value = "screenshot.png", help = "Output PNG path")]
        output: String,

        #[arg(long, default_value_t = 1280)]
        width: u32,

        #[arg(long, default_value_t = 800)]
        height: u32,

        #[arg(long, help = "Path to a Chrome/Chromium/Edge binary (overrides auto-detect; or set KLOAKT_CHROME)")]
        chrome: Option<String>,
    },

    /// Drive a persistent, named browser session against a running `kloakt serve`
    /// daemon. Cookies AND page/JS state survive across separate invocations.
    Session {
        #[command(subcommand)]
        action: SessionCommand,
    },

}

#[derive(Subcommand)]
enum SessionCommand {
    /// Open (or reattach to) a named session and create a page in it.
    Open {
        name: String,

        #[arg(long, default_value_t = 9222)]
        port: u16,

        #[arg(long)]
        url: Option<String>,
    },

    /// Navigate the session's page to a URL.
    Nav {
        name: String,
        url: String,
    },

    /// Evaluate a JS expression in the session's page; print the JSON value.
    Eval {
        name: String,
        expression: String,
    },

    /// Print document.body.innerText for the session's page.
    Text {
        name: String,
    },

    /// Emit an indexed accessibility/structure tree of the session's page.
    Snapshot {
        name: String,

        #[arg(long, help = "Only emit interactive elements (links, buttons, inputs, selects)")]
        interactive: bool,

        #[arg(long, default_value_t = 1500, help = "Maximum number of nodes to emit")]
        max_nodes: usize,
    },

    /// Click the first element matching a CSS selector.
    Click {
        name: String,
        selector: String,
    },

    /// Focus an element, set its value, and fire input/change events.
    Type {
        name: String,
        selector: String,
        text: String,
    },

    /// List the names of all open sessions on the daemon.
    List {
        #[arg(long, default_value_t = 9222)]
        port: u16,
    },

    /// Close the named session (drops its pages + cookies) and delete local state.
    Close {
        name: String,
    },
}


#[derive(Clone, Debug, clap::ValueEnum)]
enum DumpFormat {
    Html,
    Text,
    Links,
    Markdown,
}

#[derive(Clone, Debug, clap::ValueEnum)]
enum ExtractFormat {
    Markdown,
    Text,
    Links,
}

fn print_banner(port: u16) {
    println!(r#"
  _  ___             _    _
 | |/ / |           | |  | |
 | ' /| | ___   __ _| | _| |_
 |  < | |/ _ \ / _` | |/ / __|
 | . \| | (_) | (_| |   <| |_
 |_|\_\_|\___/ \__,_|_|\_\\__|

  Cloaked Headless Browser v{}
  CDP server: ws://127.0.0.1:{}/devtools/browser
"#, env!("CARGO_PKG_VERSION"), port);
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    // SSRF guard is on by default; --allow-private opts in to internal/loopback hosts.
    obscura_net::client::set_allow_private(args.allow_private);

    let filter = if args.verbose { "debug" } else { "warn" };
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .with_writer(std::io::stderr)
        .init();

    let obey_robots = args.obey_robots;

    match args.command {
        Some(Command::Serve { port, proxy, user_agent, stealth, workers }) => {
            print_banner(port);
            if let Some(ref proxy) = proxy {
                tracing::info!("Using proxy: {}", proxy);
            }
            if let Some(ref ua) = user_agent {
                tracing::info!("User-Agent: {}", ua);
            }
            if stealth {
                #[cfg(feature = "stealth")]
                tracing::info!(
                    "Stealth mode enabled (TLS fingerprint impersonation + tracker blocking)"
                );
                #[cfg(not(feature = "stealth"))]
                tracing::info!("Stealth mode enabled (tracker blocking)");
            }

            if workers > 1 {
                tracing::info!("{} worker processes", workers);
                run_multi_worker_serve(port, workers, proxy, stealth).await?;
            } else {
                obscura_cdp::start_with_options(port, proxy, stealth).await?;
            }
        }
        Some(Command::Fetch { url, dump, selector, wait, wait_until, user_agent, stealth, eval, quiet }) => {
            run_fetch(&url, dump, selector, wait, &wait_until, user_agent, stealth, eval, quiet, obey_robots).await?;
        }
        Some(Command::Scrape { urls, eval, concurrency, format, timeout }) => {
            run_parallel_scrape(urls, eval, concurrency, &format, timeout).await?;
        }
        Some(Command::Extract { url, format, selector, wait, wait_until, stealth, json, main, max_chars, delay, schema, har, cache_ttl }) => {
            run_extract(&url, format, selector, wait, &wait_until, stealth, json, main, max_chars, delay, schema, har, obey_robots, cache_ttl).await?;
        }
        Some(Command::Benchmark { urls, runs, json, wait_until }) => {
            run_benchmark(urls, runs, json, &wait_until).await?;
        }
        Some(Command::Snapshot { url, wait, wait_until, stealth, delay, interactive, max_nodes }) => {
            run_snapshot(&url, wait, &wait_until, stealth, delay, interactive, max_nodes, obey_robots).await?;
        }
        Some(Command::Screenshot { url, output, width, height, chrome }) => {
            run_screenshot(&url, &output, width, height, chrome).await?;
        }
        Some(Command::Session { action }) => {
            match action {
                SessionCommand::Open { name, port, url } => {
                    session::open(&name, port, url.as_deref()).await?;
                }
                SessionCommand::Nav { name, url } => {
                    session::nav(&name, &url).await?;
                }
                SessionCommand::Eval { name, expression } => {
                    session::eval(&name, &expression).await?;
                }
                SessionCommand::Text { name } => {
                    session::text(&name).await?;
                }
                SessionCommand::Snapshot { name, interactive, max_nodes } => {
                    session::snapshot(&name, interactive, max_nodes).await?;
                }
                SessionCommand::Click { name, selector } => {
                    session::click(&name, &selector).await?;
                }
                SessionCommand::Type { name, selector, text } => {
                    session::type_text(&name, &selector, &text).await?;
                }
                SessionCommand::List { port } => {
                    session::list(port).await?;
                }
                SessionCommand::Close { name } => {
                    session::close(&name).await?;
                }
            }
        }
        None => {
            print_banner(args.port);
            if let Some(ref proxy) = args.proxy {
                tracing::info!("Using proxy: {}", proxy);
            }
            obscura_cdp::start_with_options(args.port, args.proxy, false).await?;
        }
    }

    Ok(())
}

async fn run_multi_worker_serve(
    port: u16,
    workers: u16,
    proxy: Option<String>,
    stealth: bool,
) -> anyhow::Result<()> {
    use tokio::net::TcpListener;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let exe = std::env::current_exe()?;
    let mut children = Vec::new();

    for i in 0..workers {
        let worker_port = port + 1 + i;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("serve").arg("--port").arg(worker_port.to_string());
        if let Some(ref p) = proxy {
            cmd.arg("--proxy").arg(p);
        }
        if stealth {
            cmd.arg("--stealth");
        }
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());

        let child = cmd.spawn()?;
        tracing::info!("Worker {} on port {}", i + 1, worker_port);
        children.push(child);
    }

    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(&addr).await?;
    tracing::info!("Load balancer on port {}, {} workers", port, workers);

    let mut next_worker: u16 = 0;

    loop {
        let (client_stream, peer_addr) = listener.accept().await?;
        let worker_port = port + 1 + (next_worker % workers);
        next_worker = next_worker.wrapping_add(1);

        tracing::debug!("Routing {} to worker port {}", peer_addr, worker_port);

        let mut peek_buf = [0u8; 4];
        client_stream.peek(&mut peek_buf).await?;

        if &peek_buf == b"GET " {
            let mut full_peek = [0u8; 256];
            let n = client_stream.peek(&mut full_peek).await?;
            let request_line = String::from_utf8_lossy(&full_peek[..n]);

            if request_line.contains("/json") {
                let worker_addr = format!("127.0.0.1:{}", worker_port);
                match tokio::net::TcpStream::connect(&worker_addr).await {
                    Ok(mut worker_stream) => {
                        tokio::spawn(async move {
                            let std_stream = match client_stream.into_std() {
                                Ok(s) => s,
                                Err(e) => {
                                    tracing::error!(
                                        "/json: failed to convert client to std stream: {}",
                                        e
                                    );
                                    return;
                                }
                            };
                            let mut client = match tokio::net::TcpStream::from_std(std_stream) {
                                Ok(c) => c,
                                Err(e) => {
                                    tracing::error!(
                                        "/json: failed to recreate tokio TcpStream: {}",
                                        e
                                    );
                                    return;
                                }
                            };
                            let _ = tokio::io::copy_bidirectional(
                                &mut client,
                                &mut worker_stream,
                            )
                            .await;
                        });
                    }
                    Err(e) => {
                        tracing::warn!("/json worker {} unreachable: {}", worker_addr, e);
                        tokio::spawn(async move {
                            let mut s = client_stream;
                            let _ = s
                                .write_all(
                                    b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n",
                                )
                                .await;
                            let _ = s.shutdown().await;
                        });
                    }
                }
                continue;
            }
        }

        let worker_addr = format!("127.0.0.1:{}", worker_port);
        tokio::spawn(async move {
            match tokio::net::TcpStream::connect(&worker_addr).await {
                Ok(mut worker_stream) => {
                    let mut client = client_stream;
                    let _ =
                        tokio::io::copy_bidirectional(&mut client, &mut worker_stream).await;
                }
                Err(e) => {
                    tracing::warn!("worker {} unreachable: {}", worker_addr, e);
                    let mut s = client_stream;
                    let _ = s
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                        .await;
                    let _ = s.shutdown().await;
                }
            }
        });
    }
}

async fn run_fetch(
    url_str: &str,
    dump: DumpFormat,
    selector: Option<String>,
    wait_secs: u64,
    wait_until: &str,
    user_agent: Option<String>,
    stealth: bool,
    eval: Option<String>,
    quiet: bool,
    obey_robots: bool,
) -> anyhow::Result<()> {
    if obey_robots && !robots_allows(url_str, "kloakt").await {
        anyhow::bail!("Blocked by robots.txt: {}", url_str);
    }
    let context = Arc::new(BrowserContext::with_options("fetch".to_string(), None, stealth));
    let mut page = Page::new("fetch-page".to_string(), context);
    page.set_wait_timeout_secs(wait_secs); // --wait also bounds the networkidle wait

    if let Some(ref ua) = user_agent {
        page.http_client.set_user_agent(ua).await;
    }

    let wait_condition = obscura_browser::lifecycle::WaitUntil::from_str(wait_until);

    if !quiet {
        eprintln!("Fetching {}...", url_str);
    }

    page.navigate_with_wait(url_str, wait_condition).await.map_err(|e| {
        anyhow::anyhow!("Failed to navigate to {}: {}", url_str, e)
    })?;

    if !quiet {
        eprintln!("Page loaded: {} - \"{}\"", page.url_string(), page.title);
    }

    if let Some(ref sel) = selector {
        let found = wait_for_selector(&mut page, sel, wait_secs).await;
        if !found {
            eprintln!("Warning: selector '{}' not found after {}s", sel, wait_secs);
        }
    }

    if let Some(ref expr) = eval {
        let result = page.evaluate(expr);
        match result {
            serde_json::Value::String(s) => println!("{}", s),
            serde_json::Value::Null => println!("null"),
            other => println!("{}", other),
        }
        return Ok(());
    }

    match dump {
        DumpFormat::Html => {
            dump_html(&page);
        }
        DumpFormat::Text => {
            dump_text(&mut page);
        }
        DumpFormat::Links => {
            dump_links(&page);
        }
        DumpFormat::Markdown => {
            dump_markdown(&mut page);
        }
    }

    Ok(())
}

async fn wait_for_selector(page: &mut Page, selector: &str, timeout_secs: u64) -> bool {
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(timeout_secs);
    loop {
        let found = page.with_dom(|dom| {
            dom.query_selector(selector).ok().flatten().is_some()
        }).unwrap_or(false);

        if found {
            return true;
        }

        if tokio::time::Instant::now() >= deadline {
            return false;
        }

        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    }
}

fn dump_html(page: &Page) {
    page.with_dom(|dom| {
        if let Ok(Some(html_node)) = dom.query_selector("html") {
            let html = dom.outer_html(html_node);
            println!("<!DOCTYPE html>");
            println!("{}", html);
        } else {
            let doc = dom.document();
            let html = dom.inner_html(doc);
            println!("{}", html);
        }
    });
}

fn dump_text(page: &mut Page) {
    page.with_dom(|dom| {
        if let Ok(Some(body)) = dom.query_selector("body") {
            let text = extract_readable_text(dom, body);
            println!("{}", text.trim());
        }
    });
}

fn extract_readable_text(dom: &obscura_dom::DomTree, node_id: obscura_dom::NodeId) -> String {
    use obscura_dom::NodeData;

    let mut result = String::new();
    let node = match dom.get_node(node_id) {
        Some(n) => n,
        None => return result,
    };

    match &node.data {
        NodeData::Text { contents } => {
            let trimmed = contents.trim();
            if !trimmed.is_empty() {
                result.push_str(trimmed);
            }
        }
        NodeData::Element { name, .. } => {
            let tag = name.local.as_ref();
            let is_block = matches!(
                tag,
                "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                    | "li" | "tr" | "br" | "hr" | "blockquote" | "pre"
                    | "section" | "article" | "header" | "footer" | "nav"
                    | "main" | "aside" | "figure" | "figcaption" | "table"
                    | "thead" | "tbody" | "tfoot" | "dl" | "dt" | "dd"
                    | "ul" | "ol"
            );

            if tag == "script" || tag == "style" {
                return result;
            }

            if is_block {
                result.push('\n');
            }

            for child_id in dom.children(node_id) {
                result.push_str(&extract_readable_text(dom, child_id));
            }

            if is_block {
                result.push('\n');
            }
        }
        _ => {
            for child_id in dom.children(node_id) {
                result.push_str(&extract_readable_text(dom, child_id));
            }
        }
    }

    result
}

async fn run_parallel_scrape(
    urls: Vec<String>,
    eval: Option<String>,
    concurrency: usize,
    format: &str,
    timeout_secs: u64,
) -> anyhow::Result<()> {
    let total = urls.len();
    let start = Instant::now();

    eprintln!(
        "Scraping {} URLs with {} concurrent workers (per-worker timeout: {}s)...",
        total, concurrency, timeout_secs
    );

    let worker_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("obscura-worker")))
        .unwrap_or_else(|| std::path::PathBuf::from("obscura-worker"));

    if !worker_path.exists() {
        anyhow::bail!(
            "Worker binary not found at {}. Build with: cargo build --release",
            worker_path.display()
        );
    }

    let semaphore = Arc::new(tokio::sync::Semaphore::new(concurrency));
    let eval = Arc::new(eval);
    let worker_path = Arc::new(worker_path);
    let worker_timeout = Duration::from_secs(timeout_secs);
    let read_timeout = Duration::from_secs(timeout_secs.min(30));
    let shutdown_timeout = Duration::from_secs(5);

    let mut handles = Vec::new();

    for (i, url) in urls.into_iter().enumerate() {
        let sem = semaphore.clone();
        let eval = eval.clone();
        let worker_path = worker_path.clone();

        let handle = tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();
            let task_start = Instant::now();

            let mut child = match TokioCommand::new(worker_path.as_ref())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                Ok(c) => c,
                Err(e) => {
                    return serde_json::json!({
                        "url": url,
                        "error": format!("Failed to spawn worker: {}", e),
                        "time_ms": task_start.elapsed().as_millis(),
                    });
                }
            };

            let mut stdin = match child.stdin.take() {
                Some(stdin) => stdin,
                None => {
                    let _ = timeout(shutdown_timeout, child.kill()).await;
                    return serde_json::json!({
                        "url": url,
                        "error": "Failed to open worker stdin",
                        "time_ms": task_start.elapsed().as_millis(),
                    });
                }
            };
            let stdout = match child.stdout.take() {
                Some(stdout) => stdout,
                None => {
                    let _ = timeout(shutdown_timeout, child.kill()).await;
                    return serde_json::json!({
                        "url": url,
                        "error": "Failed to open worker stdout",
                        "time_ms": task_start.elapsed().as_millis(),
                    });
                }
            };
            let mut reader = BufReader::new(stdout);

            let worker_result: Result<serde_json::Value, String> = match timeout(worker_timeout, async {
                let nav_cmd = serde_json::json!({"cmd": "navigate", "url": url});
                let mut line = serde_json::to_string(&nav_cmd).unwrap();
                line.push('\n');
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    return Err("Write failed".to_string());
                }
                if stdin.flush().await.is_err() {
                    return Err("Write failed".to_string());
                }

                let mut resp_line = String::new();
                match timeout(read_timeout, reader.read_line(&mut resp_line)).await {
                    Ok(Ok(bytes)) if bytes > 0 => {}
                    Ok(Ok(_)) | Ok(Err(_)) => return Err("Read failed".to_string()),
                    Err(_) => return Err("timeout".to_string()),
                };

                let nav_resp: serde_json::Value =
                    serde_json::from_str(resp_line.trim()).unwrap_or(serde_json::json!({"ok": false}));

                if !nav_resp["ok"].as_bool().unwrap_or(false) {
                    return Err(
                        nav_resp["error"]
                            .as_str()
                            .unwrap_or("navigate failed")
                            .to_string(),
                    );
                }

                let title = nav_resp["result"]["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();

                let eval_result = if let Some(ref expr) = *eval {
                    let eval_cmd = serde_json::json!({"cmd": "evaluate", "expression": expr});
                    let mut line = serde_json::to_string(&eval_cmd).unwrap();
                    line.push('\n');
                    if stdin.write_all(line.as_bytes()).await.is_err() {
                        return Err("Write failed".to_string());
                    }
                    if stdin.flush().await.is_err() {
                        return Err("Write failed".to_string());
                    }

                    let mut resp_line = String::new();
                    match timeout(read_timeout, reader.read_line(&mut resp_line)).await {
                        Ok(Ok(bytes)) if bytes > 0 => {
                            let resp: serde_json::Value = serde_json::from_str(resp_line.trim())
                                .unwrap_or(serde_json::json!({"ok": false}));
                            resp["result"].clone()
                        }
                        Ok(Ok(_)) | Ok(Err(_)) => return Err("Read failed".to_string()),
                        Err(_) => return Err("timeout".to_string()),
                    }
                } else {
                    serde_json::Value::Null
                };

                let shutdown_cmd = serde_json::json!({"cmd": "shutdown"});
                let mut line = serde_json::to_string(&shutdown_cmd).unwrap();
                line.push('\n');
                let _ = stdin.write_all(line.as_bytes()).await;
                let _ = stdin.flush().await;
                let _ = timeout(shutdown_timeout, child.wait()).await;

                Ok(serde_json::json!({
                    "url": url,
                    "title": title,
                    "eval": eval_result,
                    "time_ms": task_start.elapsed().as_millis(),
                    "worker": i,
                }))
            })
            .await
            {
                Ok(result) => result,
                Err(_) => Err("timeout".to_string()),
            };

            match worker_result {
                Ok(result) => result,
                Err(error) => {
                    let _ = timeout(shutdown_timeout, child.kill()).await;
                    serde_json::json!({
                        "url": url,
                        "error": error,
                        "time_ms": task_start.elapsed().as_millis(),
                    })
                }
            }
        });

        handles.push(handle);
    }

    let mut results = Vec::new();
    for handle in handles {
        match handle.await {
            Ok(result) => results.push(result),
            Err(e) => results.push(serde_json::json!({"error": e.to_string()})),
        }
    }

    let total_time = start.elapsed();

    if format == "json" {
        let output = serde_json::json!({
            "total_urls": total,
            "concurrency": concurrency,
            "total_time_ms": total_time.as_millis(),
            // Guard against division by zero (empty URL list) — NaN is not serializable as JSON.
            "avg_time_ms": if total > 0 { total_time.as_millis() as f64 / total as f64 } else { 0.0 },
            "results": results,
        });
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        for r in &results {
            let url = r["url"].as_str().unwrap_or("?");
            let title = r["title"].as_str().unwrap_or("");
            let time = r["time_ms"].as_u64().unwrap_or(0);
            let eval = &r["eval"];
            if eval.is_null() {
                println!("{}ms\t{}\t{}", time, url, title);
            } else {
                println!("{}ms\t{}\t{}", time, url, eval);
            }
        }
        eprintln!(
            "\nTotal: {}ms for {} URLs ({} concurrent)",
            total_time.as_millis(),
            total,
            concurrency
        );
    }

    Ok(())
}

async fn run_extract(
    url_str: &str,
    format: ExtractFormat,
    selector: Option<String>,
    wait_secs: u64,
    wait_until: &str,
    stealth: bool,
    json_output: bool,
    main_only: bool,
    max_chars: Option<usize>,
    delay_ms: u64,
    schema: Option<String>,
    har: Option<String>,
    obey_robots: bool,
    cache_ttl: u64,
) -> anyhow::Result<()> {
    // Cache key covers everything that changes the output.
    let cache_key = cache_key_for(&[
        url_str,
        &format!("{:?}", format),
        &main_only.to_string(),
        &max_chars.map(|n| n.to_string()).unwrap_or_default(),
        schema.as_deref().unwrap_or(""),
        wait_until,
    ]);
    if cache_ttl > 0 {
        if let Some(cached) = cache_lookup(&cache_key, cache_ttl) {
            print!("{}", cached);
            return Ok(());
        }
    }

    if obey_robots && !robots_allows(url_str, "kloakt").await {
        anyhow::bail!("Blocked by robots.txt: {}", url_str);
    }
    let context = Arc::new(BrowserContext::with_options("extract".to_string(), None, stealth));
    let mut page = Page::new("extract-page".to_string(), context);
    page.set_wait_timeout_secs(wait_secs); // --wait also bounds the networkidle wait

    let wait_condition = obscura_browser::lifecycle::WaitUntil::from_str(wait_until);
    let start = Instant::now();

    page.navigate_with_wait(url_str, wait_condition).await.map_err(|e| {
        anyhow::anyhow!("Failed to navigate to {}: {}", url_str, e)
    })?;

    if let Some(ref sel) = selector {
        let found = wait_for_selector(&mut page, sel, wait_secs).await;
        if !found {
            eprintln!("Warning: selector '{}' not found after {}s", sel, wait_secs);
        }
    }

    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }

    // Detect (not solve) captcha / bot-wall challenges so callers know the page is gated.
    let challenge = detect_challenge(&mut page);
    if let Some(ref c) = challenge {
        eprintln!("Warning: page appears gated by a '{}' challenge — extracted content may be a block page, not the real content", c);
    }

    if let Some(har_path) = har.as_deref() {
        let har_json = build_har(&page);
        std::fs::write(har_path, serde_json::to_string_pretty(&har_json)?)
            .map_err(|e| anyhow::anyhow!("Failed to write HAR to {}: {}", har_path, e))?;
        eprintln!("Wrote {} network entries to {}", page.network_events.len(), har_path);
    }

    // Structured field extraction (--schema): runs on the full DOM, before main_only strips it.
    if let Some(schema_str) = schema.as_deref() {
        let parsed: serde_json::Map<String, serde_json::Value> = serde_json::from_str(schema_str)
            .map_err(|e| anyhow::anyhow!(
                "Invalid --schema JSON (expected an object of field -> CSS selector): {}", e
            ))?;
        let js = build_schema_js(&parsed);
        let data = match page.evaluate(&js) {
            serde_json::Value::String(s) => {
                serde_json::from_str::<serde_json::Value>(&s).unwrap_or(serde_json::Value::Null)
            }
            other => other,
        };
        let out = serde_json::json!({
            "url": page.url_string(),
            "data": data,
            "challenge": challenge,
            "elapsed_ms": start.elapsed().as_millis(),
        });
        let output = format!("{}\n", serde_json::to_string_pretty(&out)?);
        if cache_ttl > 0 {
            cache_store(&cache_key, &output);
        }
        print!("{}", output);
        return Ok(());
    }

    if main_only {
        page.evaluate(r#"
            (function() {
                var selectors = ['nav', 'header', 'footer', '[role="navigation"]',
                    '[role="banner"]', '[role="contentinfo"]', '.sidebar', '#sidebar',
                    '.nav', '.menu', '.header', '.footer', '.breadcrumb', '.pagination',
                    '.cookie-banner', '.ad', '.advertisement'];
                selectors.forEach(function(sel) {
                    var els = document.querySelectorAll(sel);
                    for (var i = 0; i < els.length; i++) els[i].remove();
                });
            })()
        "#);
    }

    let title = page.title.clone();
    let url = page.url_string();
    let elapsed_ms = start.elapsed().as_millis();

    // Pre-extract fallback data BEFORE smart_extract — it removes meta/script/noscript from DOM
    let parsed_meta: serde_json::Value = match page.evaluate(
        r#"JSON.stringify(Array.from(document.querySelectorAll('meta')).reduce(function(a,m){var n=(m.getAttribute('name')||'').toLowerCase();var p=(m.getAttribute('property')||'').toLowerCase();var v=m.getAttribute('content')||'';if(!v)return a;if(n==='description'||p==='description')a.desc=v;if(p==='og:title')a.ogTitle=v;if(p==='og:description')a.ogDesc=v;if(p==='og:image')a.ogImage=v;if(p==='og:url')a.ogUrl=v;return a},{}))"#
    ) {
        serde_json::Value::String(s) => serde_json::from_str(&s).unwrap_or(serde_json::json!({})),
        _ => serde_json::json!({}),
    };
    let pre_noscript = page.evaluate(
        r#"Array.from(document.querySelectorAll('noscript')).map(function(n){var t=n.textContent||'';t=t.replace(/<[^>]+>/g,' ').replace(/\s+/g,' ').trim();return t}).filter(function(t){return t.length>50&&!/javascript|enable|stylesheet|\.css|opacity|display\s*:/i.test(t)}).join('\n\n')"#
    );
    let pre_jsonld = page.evaluate(
        r#"Array.from(document.querySelectorAll('script[type="application/ld+json"]')).map(function(el){try{var d=JSON.parse(el.textContent);var p=[];if(d.name)p.push('**'+d.name+'**');if(d.description)p.push(d.description);if(d.articleBody)p.push(d.articleBody);return p.join('\n\n')}catch(e){return ''}}).filter(function(s){return s}).join('\n\n')"#
    );
    let pre_canonical = match page.evaluate(
        r#"(document.querySelector('link[rel="canonical"]')||{}).href||''"#
    ) {
        serde_json::Value::String(s) => s,
        _ => String::new(),
    };
    let pre_body_text = page.evaluate(
        r#"(document.body?document.body.innerText||'':'').replace(/\s+/g,' ').trim().substring(0,5000)"#
    );

    let mut content = match format {
        ExtractFormat::Markdown => {
            smart_extract(&mut page)
        }
        ExtractFormat::Text => {
            get_text(&mut page)
        }
        ExtractFormat::Links => {
            get_links_text(&page)
        }
    };

    // Fallback: assemble from pre-extracted meta/structured data
    if content.trim().is_empty() || content.trim().len() < 50 {
        let mut parts: Vec<String> = Vec::new();

        if !title.trim().is_empty() {
            parts.push(format!("# {}", title.trim()));
        }

        let desc = parsed_meta.get("desc").and_then(|v| v.as_str()).unwrap_or("");
        let og_title = parsed_meta.get("ogTitle").and_then(|v| v.as_str()).unwrap_or("");
        let og_desc = parsed_meta.get("ogDesc").and_then(|v| v.as_str()).unwrap_or("");
        let og_url = parsed_meta.get("ogUrl").and_then(|v| v.as_str()).unwrap_or("");
        let og_image = parsed_meta.get("ogImage").and_then(|v| v.as_str()).unwrap_or("");

        if !og_title.is_empty() {
            parts.push(format!("**{}**", og_title.trim()));
        }
        if !desc.is_empty() {
            parts.push(desc.trim().to_string());
        }
        if !og_desc.is_empty() && og_desc != desc {
            parts.push(og_desc.trim().to_string());
        }
        if !og_url.is_empty() {
            parts.push(format!("URL: {}", og_url));
        }
        if !og_image.is_empty() {
            parts.push(format!("![og:image]({})", og_image));
        }

        if let serde_json::Value::String(s) = pre_noscript {
            if !s.trim().is_empty() {
                parts.push(s.trim().to_string());
            }
        }

        if let serde_json::Value::String(s) = pre_jsonld {
            if !s.trim().is_empty() {
                parts.push(s.trim().to_string());
            }
        }

        if let serde_json::Value::String(s) = pre_body_text {
            let body = s.trim();
            if body.len() > 100 {
                parts.push(body.to_string());
            }
        }

        let fallback_content = parts.join("\n\n");
        if !fallback_content.trim().is_empty() {
            content = fallback_content;
        }
    }

    if let Some(cap) = max_chars {
        if cap > 0 && content.len() > cap {
            // Find a safe UTF-8 boundary at or below `cap`. (str::floor_char_boundary
            // is only stable on Rust 1.93+, so walk back manually for portability.)
            let mut end = cap.min(content.len());
            while end > 0 && !content.is_char_boundary(end) {
                end -= 1;
            }
            let truncated = &content[..end];
            // Prefer cutting at the last newline; otherwise use the safe boundary.
            // Both are guaranteed char boundaries, so the final slice cannot panic.
            let cut = truncated.rfind('\n').unwrap_or(end);
            content = format!("{}\n\n[...truncated at {} bytes]", &content[..cut], cut);
        }
    }

    let rendered = if json_output {
        let lang = match page.evaluate("document.documentElement.lang||''") {
            serde_json::Value::String(s) => s,
            _ => String::new(),
        };
        let meta_obj = serde_json::json!({
            "description": parsed_meta.get("desc").and_then(|v| v.as_str()).unwrap_or(""),
            "og_title": parsed_meta.get("ogTitle").and_then(|v| v.as_str()).unwrap_or(""),
            "og_description": parsed_meta.get("ogDesc").and_then(|v| v.as_str()).unwrap_or(""),
            "og_image": parsed_meta.get("ogImage").and_then(|v| v.as_str()).unwrap_or(""),
            "canonical": pre_canonical,
            "lang": lang,
        });

        let output = serde_json::json!({
            "url": url,
            "title": title,
            "content": content,
            "meta": meta_obj,
            "challenge": challenge,
            "elapsed_ms": elapsed_ms,
        });
        format!("{}\n", serde_json::to_string_pretty(&output)?)
    } else {
        format!("{}\n", content)
    };

    if cache_ttl > 0 {
        cache_store(&cache_key, &rendered);
    }
    print!("{}", rendered);

    Ok(())
}

/// Disk cache for rendered extract output, so an agent re-fetching the same URL within the
/// TTL skips the whole browser run. Stored under <tmp>/kloakt-cache/<key>.cache as
/// "<unix_ts>\n<output>". Best-effort: any IO error silently disables caching.
fn cache_key_for(parts: &[&str]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        p.hash(&mut h);
        0u8.hash(&mut h); // separator so ["a","b"] != ["ab"]
    }
    format!("{:016x}", h.finish())
}

fn cache_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("kloakt-cache")
}

fn cache_lookup(key: &str, ttl_secs: u64) -> Option<String> {
    let path = cache_dir().join(format!("{}.cache", key));
    let data = std::fs::read_to_string(&path).ok()?;
    let (ts_line, body) = data.split_once('\n')?;
    let ts: u64 = ts_line.trim().parse().ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    if now.saturating_sub(ts) <= ttl_secs {
        Some(body.to_string())
    } else {
        None
    }
}

fn cache_store(key: &str, output: &str) {
    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(dir.join(format!("{}.cache", key)), format!("{}\n{}", now, output));
}

/// One measured load of a URL: timing plus cheap "cost" proxies (requests, bytes, DOM size).
struct BenchSample {
    load_ms: u128,
    requests: usize,
    bytes: usize,
    dom_nodes: u64,
}

async fn bench_one(url_str: &str, wait_until: &str) -> anyhow::Result<BenchSample> {
    let context = Arc::new(BrowserContext::with_options("bench".to_string(), None, false));
    let mut page = Page::new("bench-page".to_string(), context);
    let wait_condition = obscura_browser::lifecycle::WaitUntil::from_str(wait_until);
    let start = Instant::now();
    page.navigate_with_wait(url_str, wait_condition)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to navigate to {}: {}", url_str, e))?;
    let load_ms = start.elapsed().as_millis();
    let dom_nodes = match page.evaluate("document.getElementsByTagName('*').length") {
        // JS numbers come back as floats (e.g. 12.0), so fall back to as_f64.
        serde_json::Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)).unwrap_or(0),
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    };
    let requests = page.network_events.len();
    let bytes = page.network_events.iter().map(|e| e.body_size).sum();
    Ok(BenchSample { load_ms, requests, bytes, dom_nodes })
}

async fn run_benchmark(urls: Vec<String>, runs: u64, json: bool, wait_until: &str) -> anyhow::Result<()> {
    if urls.is_empty() {
        anyhow::bail!("benchmark requires at least one URL");
    }
    let mut results = Vec::new();
    for url in &urls {
        let mut samples = Vec::new();
        let mut error: Option<String> = None;
        for _ in 0..runs {
            match bench_one(url, wait_until).await {
                Ok(s) => samples.push(s),
                Err(e) => { error = Some(e.to_string()); break; }
            }
        }
        if let Some(err) = error {
            results.push(serde_json::json!({ "url": url, "error": err }));
            continue;
        }
        let n = samples.len() as u128;
        let avg_ms = samples.iter().map(|s| s.load_ms).sum::<u128>() / n.max(1);
        let min_ms = samples.iter().map(|s| s.load_ms).min().unwrap_or(0);
        let max_ms = samples.iter().map(|s| s.load_ms).max().unwrap_or(0);
        let last = samples.last().unwrap();
        results.push(serde_json::json!({
            "url": url,
            "runs": samples.len(),
            "avg_load_ms": avg_ms,
            "min_load_ms": min_ms,
            "max_load_ms": max_ms,
            "requests": last.requests,
            "bytes": last.bytes,
            "dom_nodes": last.dom_nodes,
        }));
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "results": results }))?);
    } else {
        println!("{:<45} {:>9} {:>5} {:>5} {:>8} {:>6} {:>8}", "URL", "avg(ms)", "min", "max", "reqs", "nodes", "bytes");
        for r in &results {
            let url = r["url"].as_str().unwrap_or("?");
            let short: String = if url.chars().count() > 44 {
                format!("{}…", url.chars().take(43).collect::<String>())
            } else {
                url.to_string()
            };
            if let Some(err) = r.get("error").and_then(|v| v.as_str()) {
                println!("{:<45} ERROR: {}", short, err);
            } else {
                println!("{:<45} {:>9} {:>5} {:>5} {:>8} {:>6} {:>8}",
                    short,
                    r["avg_load_ms"].as_u64().unwrap_or(0),
                    r["min_load_ms"].as_u64().unwrap_or(0),
                    r["max_load_ms"].as_u64().unwrap_or(0),
                    r["requests"].as_u64().unwrap_or(0),
                    r["dom_nodes"].as_u64().unwrap_or(0),
                    r["bytes"].as_u64().unwrap_or(0),
                );
            }
        }
    }
    Ok(())
}

/// Fetch and consult the site's robots.txt for `url_str`. Returns true (allowed) on any
/// fetch/parse error or missing file — fail-open, per robots convention.
async fn robots_allows(url_str: &str, agent: &str) -> bool {
    let url = match url::Url::parse(url_str) {
        Ok(u) => u,
        Err(_) => return true,
    };
    let host = match url.host_str() {
        Some(h) => h.to_string(),
        None => return true,
    };
    let robots_url = format!("{}://{}/robots.txt", url.scheme(), host);
    let cache = obscura_net::robots::RobotsCache::new();
    if let Ok(ru) = url::Url::parse(&robots_url) {
        let client = obscura_net::client::ObscuraHttpClient::new();
        if let Ok(resp) = client.fetch(&ru).await {
            if resp.status == 200 {
                if let Ok(body) = resp.text() {
                    cache.parse_and_store(&host, &body, agent);
                }
            }
        }
    }
    cache.is_allowed(&host, url.path())
}

/// Build a HAR 1.2 log from the page's captured network events.
fn build_har(page: &Page) -> serde_json::Value {
    fn headers_array(h: &std::collections::HashMap<String, String>) -> Vec<serde_json::Value> {
        h.iter()
            .map(|(k, v)| serde_json::json!({"name": k, "value": v}))
            .collect()
    }
    let entries: Vec<serde_json::Value> = page
        .network_events
        .iter()
        .map(|e| {
            let mime = e
                .response_headers
                .get("content-type")
                .cloned()
                .unwrap_or_default();
            serde_json::json!({
                "startedDateTime": "1970-01-01T00:00:00.000Z",
                "time": e.timestamp,
                "request": {
                    "method": e.method,
                    "url": e.url,
                    "httpVersion": "HTTP/1.1",
                    "headers": headers_array(&e.headers),
                    "queryString": [],
                    "cookies": [],
                    "headersSize": -1,
                    "bodySize": -1,
                },
                "response": {
                    "status": e.status,
                    "statusText": "",
                    "httpVersion": "HTTP/1.1",
                    "headers": headers_array(&e.response_headers),
                    "cookies": [],
                    "content": { "size": e.body_size, "mimeType": mime },
                    "redirectURL": "",
                    "headersSize": -1,
                    "bodySize": e.body_size,
                },
                "cache": {},
                "timings": { "send": 0, "wait": 0, "receive": 0 },
            })
        })
        .collect();

    serde_json::json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "kloakt", "version": env!("CARGO_PKG_VERSION") },
            "pages": [{
                "startedDateTime": "1970-01-01T00:00:00.000Z",
                "id": "page_1",
                "title": page.url_string(),
                "pageTimings": {},
            }],
            "entries": entries,
        }
    })
}

/// Build a JS snippet that extracts a schema (field -> selector spec) into a JSON string.
/// Spec grammar: `selector` (text of first match), `selector@attr` (an attribute),
/// `selector[]` (array over all matches), `selector[]@attr` (array of an attribute).
/// Selectors/attrs/field names are emitted as JSON-escaped JS string literals (no injection).
fn build_schema_js(schema: &serde_json::Map<String, serde_json::Value>) -> String {
    fn js_str(s: &str) -> String {
        serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
    }
    let mut fields = Vec::new();
    for (field, spec_val) in schema {
        let spec = spec_val.as_str().unwrap_or("").trim();
        // Split `@attr` first so the `[]` array marker is recognized whether it sits
        // before the attribute (`a[]@href`, the documented form) or at the very end.
        let (spec, attr) = match spec.split_once('@') {
            Some((s, a)) => (s.trim(), Some(a.trim())),
            None => (spec, None),
        };
        let (selector, all) = match spec.strip_suffix("[]") {
            Some(s) => (s.trim(), true),
            None => (spec, false),
        };
        let getter = match attr {
            Some(a) => format!("el.getAttribute({})", js_str(a)),
            None => "el.textContent".to_string(),
        };
        let sel = js_str(selector);
        let expr = if all {
            format!(
                "Array.from(document.querySelectorAll({sel})).map(function(el){{var v={get};return v==null?null:String(v).trim();}})",
                sel = sel, get = getter
            )
        } else {
            format!(
                "(function(){{var el=document.querySelector({sel});if(!el)return null;var v={get};return v==null?null:String(v).trim();}})()",
                sel = sel, get = getter
            )
        };
        fields.push(format!("{}:{}", js_str(field), expr));
    }
    format!("JSON.stringify({{{}}})", fields.join(","))
}

/// Build the JS that walks the live DOM and emits an indexed accessibility/structure tree.
/// Each entry is compact: i (index), tag, depth, vis (visible), and — when present —
/// click (interactive), role, text, type/value (form fields), href (links), id + name
/// (selector identifiers), and label (accessible name / associated <label>).
/// `interactive_only` keeps just the actionable elements; `max_nodes` caps the output.
fn build_snapshot_js(interactive_only: bool, max_nodes: usize) -> String {
    format!(r#"
(function(){{
  var MAX = {max};
  var INTERACTIVE_ONLY = {interactive};
  var out = [];
  var id = 0;
  function visible(el){{
    return !!(el.offsetWidth || el.offsetHeight || (el.getClientRects && el.getClientRects().length));
  }}
  function clickable(el, tag, role){{
    if (tag === 'a' || tag === 'button' || tag === 'select' || tag === 'textarea') return true;
    if (tag === 'input') return ((el.getAttribute('type')||'text').toLowerCase() !== 'hidden');
    if (role && /^(button|link|menuitem|menuitemcheckbox|tab|checkbox|radio|switch|option)$/.test(role)) return true;
    if (el.hasAttribute && el.hasAttribute('onclick')) return true;
    return false;
  }}
  function directText(el){{
    var t = '';
    var cn = el.childNodes || [];
    for (var i=0;i<cn.length;i++){{ if (cn[i].nodeType === 3) t += cn[i].nodeValue; }}
    t = t.replace(/\s+/g,' ').trim();
    if (!t && el.children && el.children.length === 0) t = (el.textContent||'').replace(/\s+/g,' ').trim();
    return t.slice(0,160);
  }}
  function walk(el, depth){{
    if (out.length >= MAX) return;
    if (!el || el.nodeType !== 1) return;
    var tag = (el.tagName||'').toLowerCase();
    if (tag === 'script' || tag === 'style' || tag === 'noscript' || tag === 'template') return;
    var role = (el.getAttribute && (el.getAttribute('role')||'') || '').toLowerCase();
    var isClick = clickable(el, tag, role);
    var landmark = /^(main|nav|header|footer|form|section|article|aside|h1|h2|h3|h4|h5|h6|ul|ol|table)$/.test(tag);
    var txt = directText(el);
    var include = INTERACTIVE_ONLY ? isClick
                                   : (isClick || landmark || (txt.length > 0) || (role.length > 0));
    if (include) {{
      var node = {{ i: id++, tag: tag, depth: depth, vis: visible(el) }};
      if (isClick) node.click = true;
      if (role) node.role = role;
      if (txt) node.text = txt;
      if (tag === 'input' || tag === 'select' || tag === 'textarea') {{
        var ty = el.getAttribute && el.getAttribute('type'); if (ty) node.type = ty.toLowerCase();
        if (el.value) node.value = String(el.value).slice(0,120);
        if (el.disabled) node.disabled = true;
      }}
      if (tag === 'a') {{ var h = el.getAttribute('href'); if (h) node.href = h; }}
      // Identifiers an agent needs to build a selector for this element.
      if (el.id) node.id = String(el.id).slice(0,80);
      var nm = el.getAttribute && el.getAttribute('name');
      if (nm) node.name = String(nm).slice(0,80);
      // Accessible label: aria-label/placeholder/alt/title, falling back to an
      // associated <label> (for="id" or wrapping) for form controls.
      var label = el.getAttribute && (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('alt') || el.getAttribute('title'));
      if (!label && (tag === 'input' || tag === 'select' || tag === 'textarea' || tag === 'button')) {{
        try {{
          if (el.id) {{ var lf = document.querySelector('label[for=' + JSON.stringify(el.id) + ']'); if (lf) label = lf.textContent; }}
          if (!label && el.closest) {{ var lc = el.closest('label'); if (lc) label = lc.textContent; }}
        }} catch(e) {{}}
      }}
      if (label) node.label = String(label).replace(/\s+/g,' ').trim().slice(0,120);
      out.push(node);
    }}
    var ch = el.children || [];
    for (var j=0;j<ch.length;j++) walk(ch[j], depth+1);
  }}
  try {{ walk(document.body, 0); }} catch(e) {{}}
  return JSON.stringify(out);
}})()
"#, max = max_nodes, interactive = if interactive_only { "true" } else { "false" })
}

/// `kloakt snapshot` — render the page, then emit an indexed structure tree (always JSON).
#[allow(clippy::too_many_arguments)]
async fn run_snapshot(
    url_str: &str,
    wait_secs: u64,
    wait_until: &str,
    stealth: bool,
    delay_ms: u64,
    interactive: bool,
    max_nodes: usize,
    obey_robots: bool,
) -> anyhow::Result<()> {
    if obey_robots && !robots_allows(url_str, "kloakt").await {
        anyhow::bail!("Blocked by robots.txt: {}", url_str);
    }
    let context = Arc::new(BrowserContext::with_options("snapshot".to_string(), None, stealth));
    let mut page = Page::new("snapshot-page".to_string(), context);
    page.set_wait_timeout_secs(wait_secs);

    let wait_condition = obscura_browser::lifecycle::WaitUntil::from_str(wait_until);
    let start = Instant::now();
    page.navigate_with_wait(url_str, wait_condition).await.map_err(|e| {
        anyhow::anyhow!("Failed to navigate to {}: {}", url_str, e)
    })?;

    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }

    let challenge = detect_challenge(&mut page);
    let js = build_snapshot_js(interactive, max_nodes);
    let nodes = match page.evaluate(&js) {
        serde_json::Value::String(s) => {
            serde_json::from_str::<serde_json::Value>(&s).unwrap_or_else(|_| serde_json::Value::Array(vec![]))
        }
        other => other,
    };
    let count = nodes.as_array().map(|a| a.len()).unwrap_or(0);

    let out = serde_json::json!({
        "url": page.url_string(),
        "title": page.title.clone(),
        "count": count,
        "nodes": nodes,
        "challenge": challenge,
        "elapsed_ms": start.elapsed().as_millis(),
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// Locate a usable Chrome/Chromium/Edge binary: explicit flag, then env, then common
/// install paths, then PATH. kloakt has no rasterizer of its own, so screenshots delegate.
fn find_chrome(explicit: Option<&str>) -> Option<String> {
    if let Some(p) = explicit {
        if std::path::Path::new(p).exists() {
            return Some(p.to_string());
        }
    }
    for var in ["KLOAKT_CHROME", "CHROME_PATH"] {
        if let Ok(p) = std::env::var(var) {
            if !p.is_empty() && std::path::Path::new(&p).exists() {
                return Some(p);
            }
        }
    }
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
        "/snap/bin/chromium",
    ];
    for c in candidates {
        if std::path::Path::new(c).exists() {
            return Some(c.to_string());
        }
    }
    for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome"] {
        if let Ok(out) = std::process::Command::new("which").arg(name).output() {
            if out.status.success() {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !p.is_empty() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// `kloakt screenshot` — delegate to a system Chrome for a real PNG (kloakt has no rasterizer).
async fn run_screenshot(
    url_str: &str,
    output: &str,
    width: u32,
    height: u32,
    chrome: Option<String>,
) -> anyhow::Result<()> {
    let chrome_bin = find_chrome(chrome.as_deref()).ok_or_else(|| anyhow::anyhow!(
        "No Chrome/Chromium/Edge found. kloakt renders DOM+JS but has no rasterizer, so screenshots \
         delegate to a system browser. Install Chrome/Chromium or pass --chrome <path> (or set KLOAKT_CHROME)."
    ))?;

    let status = std::process::Command::new(&chrome_bin)
        .arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--no-sandbox")
        .arg("--hide-scrollbars")
        .arg(format!("--window-size={},{}", width, height))
        .arg(format!("--screenshot={}", output))
        .arg(url_str)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| anyhow::anyhow!("Failed to launch Chrome at {}: {}", chrome_bin, e))?;

    if !status.success() || !std::path::Path::new(output).exists() {
        anyhow::bail!("Chrome screenshot failed (exit {:?}) — no PNG written to {}", status.code(), output);
    }

    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "output": output,
        "width": width,
        "height": height,
        "renderer": chrome_bin,
    }))?);
    Ok(())
}

/// JS that detects common captcha / bot-wall challenges on the loaded page. Returns the
/// challenge type as a string, or "" if none. This is *detection only* — kloakt reports that
/// a page is gated so an agent can stop and back off; it does not attempt to solve or evade.
const CHALLENGE_JS: &str = r#"
(function(){
    var has = function(sel){ try { return !!document.querySelector(sel); } catch(e){ return false; } };
    var title = (document.title||'').toLowerCase();
    if (typeof window.grecaptcha !== 'undefined' || has('.g-recaptcha') || has('iframe[src*="recaptcha"]')) return 'recaptcha';
    if (typeof window.hcaptcha !== 'undefined' || has('.h-captcha') || has('iframe[src*="hcaptcha"]')) return 'hcaptcha';
    if (has('.cf-turnstile') || has('iframe[src*="challenges.cloudflare.com"]') || typeof window.turnstile !== 'undefined') return 'turnstile';
    if (has('#cf-challenge-running') || has('#challenge-form') || typeof window._cf_chl_opt !== 'undefined' || title.indexOf('just a moment') >= 0) return 'cloudflare';
    if (has('iframe[src*="datadome"]') || has('script[src*="datadome"]')) return 'datadome';
    if (typeof window._px !== 'undefined' || has('script[src*="perimeterx"]') || has('script[src*="px-cdn"]')) return 'perimeterx';
    return '';
})()
"#;

/// Returns Some(challenge_type) if the page appears gated by a captcha / bot wall.
fn detect_challenge(page: &mut Page) -> Option<String> {
    match page.evaluate(CHALLENGE_JS) {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}

fn get_markdown(page: &mut Page) -> String {
    let code = MARKDOWN_JS;
    let result = page.evaluate(code);
    match result {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    }
}

fn get_text(page: &mut Page) -> String {
    let mut out = String::new();
    page.with_dom(|dom| {
        if let Ok(Some(body)) = dom.query_selector("body") {
            out = extract_readable_text(dom, body).trim().to_string();
        }
    });
    out
}

fn get_links_text(page: &Page) -> String {
    let base_url = page.url.clone();
    let mut lines = Vec::new();
    page.with_dom(|dom| {
        let links = dom.query_selector_all("a").unwrap_or_default();
        for link_id in links {
            if let Some(node) = dom.get_node(link_id) {
                let href = node.get_attribute("href").unwrap_or_default().to_string();
                let text = dom.text_content(link_id);
                let text = text.trim();
                let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                    href.clone()
                } else if let Some(ref base) = base_url {
                    base.join(&href).map(|u| u.to_string()).unwrap_or(href.clone())
                } else {
                    href.clone()
                };
                if !full_url.is_empty() {
                    if text.is_empty() {
                        lines.push(full_url);
                    } else {
                        lines.push(format!("{}\t{}", full_url, text));
                    }
                }
            }
        }
    });
    lines.join("\n")
}

const MARKDOWN_JS: &str = r#"
(function() {
    var base = document.location ? document.location.href : '';
    function resolveUrl(u) {
        if (!u || u.match(/^(https?:|mailto:|javascript:|#|data:)/i)) return u;
        if (u.indexOf('//')=== 0) return 'https:' + u;
        try { return new URL(u, base).href; } catch(e) { return u; }
    }
    function toMd(el, depth) {
        if (!el) return '';
        if (el.nodeType === 3) {
            var t = el.textContent || '';
            if (!t.trim()) return t.indexOf('\n') >= 0 ? '\n' : ' ';
            return t;
        }
        if (el.nodeType !== 1) return '';
        var tag = (el.tagName || '').toLowerCase();
        if (tag === 'script' || tag === 'style' || tag === 'noscript' || tag === 'link' || tag === 'meta') return '';
        var children = '';
        var cn = el.childNodes || [];
        for (var i = 0; i < cn.length; i++) children += toMd(cn[i], depth);
        children = children.replace(/\n{3,}/g, '\n\n');
        if (!children.trim() && tag !== 'br' && tag !== 'hr' && tag !== 'img') return '';
        switch(tag) {
            case 'h1': return '\n# ' + children.trim() + '\n\n';
            case 'h2': return '\n## ' + children.trim() + '\n\n';
            case 'h3': return '\n### ' + children.trim() + '\n\n';
            case 'h4': return '\n#### ' + children.trim() + '\n\n';
            case 'h5': return '\n##### ' + children.trim() + '\n\n';
            case 'h6': return '\n###### ' + children.trim() + '\n\n';
            case 'p': return '\n' + children.trim() + '\n\n';
            case 'br': return '\n';
            case 'hr': return '\n---\n\n';
            case 'strong': case 'b': return '**' + children + '**';
            case 'em': case 'i': return '*' + children + '*';
            case 'code': return '`' + children + '`';
            case 'pre': return '\n```\n' + children + '\n```\n\n';
            case 'blockquote': return '\n> ' + children.trim().replace(/\n/g, '\n> ') + '\n\n';
            case 'a':
                var href = resolveUrl(el.getAttribute('href') || '');
                if (href && children.trim()) return '[' + children.trim() + '](' + href + ')';
                return children;
            case 'img':
                var src = resolveUrl(el.getAttribute('src') || '');
                var alt = el.getAttribute('alt') || '';
                if (src) return '![' + alt + '](' + src + ')';
                return '';
            case 'ul': case 'ol':
                return '\n' + children + '\n';
            case 'li':
                var parent = el.parentNode;
                var isOrdered = parent && parent.tagName && parent.tagName.toLowerCase() === 'ol';
                var bullet = isOrdered ? '1. ' : '- ';
                return bullet + children.trim() + '\n';
            case 'table': return '\n' + children + '\n';
            case 'thead': case 'tbody': case 'tfoot': return children;
            case 'tr':
                var cells = [];
                var tds = el.childNodes || [];
                for (var j = 0; j < tds.length; j++) {
                    if (tds[j].nodeType === 1) cells.push(toMd(tds[j], depth).trim());
                }
                return '| ' + cells.join(' | ') + ' |\n';
            case 'th': case 'td': return children;
            case 'div': case 'section': case 'article': case 'main': case 'aside': case 'nav': case 'header': case 'footer':
                return '\n' + children;
            case 'span': return children;
            default: return children;
        }
    }
    var body = document.body || document.documentElement;
    var md = toMd(body, 0);
    md = md.replace(/\n{3,}/g, '\n\n').trim();
    return md;
})()
"#;

fn dump_markdown(page: &mut Page) {
    println!("{}", get_markdown(page));
}

fn smart_extract(page: &mut Page) -> String {
    let result = page.evaluate(SMART_EXTRACT_JS);
    match result {
        serde_json::Value::String(s) if !s.trim().is_empty() => s,
        _ => get_markdown(page),
    }
}

const SMART_EXTRACT_JS: &str = r#"
(function() {
    // Phase 1: Remove noise elements
    var noiseSelectors = [
        'script', 'style', 'noscript', 'link', 'meta', 'svg', 'iframe',
        'nav', '[role="navigation"]', '[role="banner"]', '[role="contentinfo"]',
        '.cookie-banner', '.cookie-consent', '.cookie-notice', '#cookie-banner',
        '.gdpr', '.consent', '[class*="cookie"]', '[id*="cookie"]',
        '.popup', '.modal', '.overlay', '.dialog',
        '[class*="popup"]', '[class*="modal"]', '[class*="overlay"]',
        '.ad', '.ads', '.advertisement', '[class*="advert"]',
        '.social-share', '.share-buttons', '.social-links',
        '.newsletter', '.subscribe', '.signup',
        '.breadcrumb', '.breadcrumbs', '.pagination',
        '.sidebar', '#sidebar', '[role="complementary"]',
        'header:not(article header)', 'footer:not(article footer)',
    ];
    noiseSelectors.forEach(function(sel) {
        try {
            var els = document.querySelectorAll(sel);
            for (var i = 0; i < els.length; i++) els[i].remove();
        } catch(e) {}
    });

    // Phase 2: Find the content block by text density
    function textLength(el) {
        return (el.textContent || '').replace(/\s+/g, ' ').trim().length;
    }
    function linkLength(el) {
        var links = el.querySelectorAll('a');
        var total = 0;
        for (var i = 0; i < links.length; i++) total += textLength(links[i]);
        return total;
    }
    function score(el) {
        var text = textLength(el);
        if (text < 50) return 0;
        var link = linkLength(el);
        var linkDensity = text > 0 ? link / text : 1;
        if (linkDensity > 0.6) return 0;
        var paragraphs = el.querySelectorAll('p, li, td, blockquote, pre').length;
        return text * (1 - linkDensity) * (1 + Math.min(paragraphs, 10) * 0.1);
    }

    // Try semantic selectors first
    var contentSelectors = [
        'article', '[role="main"]', 'main',
        '.post-content', '.article-content', '.entry-content',
        '.content', '#content', '.post', '.article',
        '.mw-body-content', '.mw-parser-output',
        '#readme', '.markdown-body',
    ];

    var best = null;
    var bestScore = 0;

    for (var i = 0; i < contentSelectors.length; i++) {
        var el = document.querySelector(contentSelectors[i]);
        if (el) {
            var s = score(el);
            if (s > bestScore) {
                bestScore = s;
                best = el;
            }
        }
    }

    // Fallback: score all divs and sections
    if (!best || bestScore < 200) {
        var candidates = document.querySelectorAll('div, section, article');
        for (var i = 0; i < candidates.length; i++) {
            var s = score(candidates[i]);
            if (s > bestScore) {
                bestScore = s;
                best = candidates[i];
            }
        }
    }

    // Phase 3: Convert to markdown
    var target = best || document.body || document.documentElement;

    var base = document.location ? document.location.href : '';
    function resolveUrl(u) {
        if (!u || u.match(/^(https?:|mailto:|javascript:|#|data:)/i)) return u;
        if (u.indexOf('//')=== 0) return 'https:' + u;
        try { return new URL(u, base).href; } catch(e) { return u; }
    }

    function toMd(el, depth) {
        if (!el) return '';
        if (el.nodeType === 3) {
            var t = el.textContent || '';
            if (!t.trim()) return t.indexOf('\n') >= 0 ? '\n' : ' ';
            return t;
        }
        if (el.nodeType !== 1) return '';
        var tag = (el.tagName || '').toLowerCase();
        if (tag === 'script' || tag === 'style' || tag === 'noscript') return '';
        var children = '';
        var cn = el.childNodes || [];
        for (var i = 0; i < cn.length; i++) children += toMd(cn[i], depth);
        children = children.replace(/\n{3,}/g, '\n\n');
        if (!children.trim() && tag !== 'br' && tag !== 'hr' && tag !== 'img') return '';
        switch(tag) {
            case 'h1': return '\n# ' + children.trim() + '\n\n';
            case 'h2': return '\n## ' + children.trim() + '\n\n';
            case 'h3': return '\n### ' + children.trim() + '\n\n';
            case 'h4': return '\n#### ' + children.trim() + '\n\n';
            case 'h5': return '\n##### ' + children.trim() + '\n\n';
            case 'h6': return '\n###### ' + children.trim() + '\n\n';
            case 'p': return '\n' + children.trim() + '\n\n';
            case 'br': return '\n';
            case 'hr': return '\n---\n\n';
            case 'strong': case 'b': return '**' + children + '**';
            case 'em': case 'i': return '*' + children + '*';
            case 'code': return '`' + children + '`';
            case 'pre': return '\n```\n' + children + '\n```\n\n';
            case 'blockquote': return '\n> ' + children.trim().replace(/\n/g, '\n> ') + '\n\n';
            case 'a':
                var href = resolveUrl(el.getAttribute('href') || '');
                if (href && children.trim()) return '[' + children.trim() + '](' + href + ')';
                return children;
            case 'img':
                var src = resolveUrl(el.getAttribute('src') || '');
                var alt = el.getAttribute('alt') || '';
                if (src) return '![' + alt + '](' + src + ')';
                return '';
            case 'ul': case 'ol': return '\n' + children + '\n';
            case 'li':
                var parent = el.parentNode;
                var isOrdered = parent && parent.tagName && parent.tagName.toLowerCase() === 'ol';
                var bullet = isOrdered ? '1. ' : '- ';
                return bullet + children.trim() + '\n';
            case 'table': return '\n' + children + '\n';
            case 'thead': case 'tbody': case 'tfoot': return children;
            case 'tr':
                var cells = [];
                var tds = el.childNodes || [];
                for (var j = 0; j < tds.length; j++) {
                    if (tds[j].nodeType === 1) cells.push(toMd(tds[j], depth).trim());
                }
                return '| ' + cells.join(' | ') + ' |\n';
            case 'th': case 'td': return children;
            case 'script': case 'style': case 'noscript': return '';
            case 'div': case 'section': case 'article': case 'main': case 'aside':
            case 'header': case 'footer': case 'figure': case 'figcaption':
                return '\n' + children;
            case 'span': return children;
            default: return children;
        }
    }

    var md = toMd(target, 0);
    md = md.replace(/\n{3,}/g, '\n\n').trim();
    return md;
})()
"#;

fn dump_links(page: &Page) {
    let base_url = page.url.clone();
    page.with_dom(|dom| {
        let links = dom.query_selector_all("a").unwrap_or_default();
        for link_id in links {
            if let Some(node) = dom.get_node(link_id) {
                let href = node.get_attribute("href").unwrap_or_default().to_string();
                let text = dom.text_content(link_id);
                let text = text.trim();

                let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                    href.clone()
                } else if let Some(ref base) = base_url {
                    base.join(&href).map(|u| u.to_string()).unwrap_or(href.clone())
                } else {
                    href.clone()
                };

                if !full_url.is_empty() {
                    if text.is_empty() {
                        println!("{}", full_url);
                    } else {
                        println!("{}\t{}", full_url, text);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_js(field: &str, spec: &str) -> String {
        let mut m = serde_json::Map::new();
        m.insert(field.to_string(), serde_json::Value::String(spec.to_string()));
        build_schema_js(&m)
    }

    #[test]
    fn schema_array_attr_is_not_treated_as_selector() {
        // Regression: `a[]@href` must split `@` first, then strip the `[]` marker,
        // producing querySelectorAll("a") + getAttribute("href") — never selector "a[]"
        // (the old order strip-`[]`-first left "a[]" and returned null).
        let js = schema_js("links", "a[]@href");
        assert!(js.contains(r#"querySelectorAll("a")"#), "got: {js}");
        assert!(js.contains(r#"getAttribute("href")"#), "got: {js}");
        assert!(!js.contains("a[]"), "selector must not retain the [] marker: {js}");
    }

    #[test]
    fn schema_array_text() {
        let js = schema_js("texts", "a[]");
        assert!(js.contains(r#"querySelectorAll("a")"#));
        assert!(js.contains("el.textContent"));
    }

    #[test]
    fn schema_single_text() {
        let js = schema_js("price", ".price");
        assert!(js.contains(r#"querySelector(".price")"#));
        assert!(js.contains("el.textContent"));
        assert!(!js.contains("querySelectorAll"), "single match must not use *All: {js}");
    }

    #[test]
    fn schema_single_attr() {
        let js = schema_js("u", "a@href");
        assert!(js.contains(r#"querySelector("a")"#));
        assert!(js.contains(r#"getAttribute("href")"#));
    }

    #[test]
    fn snapshot_js_respects_flags_and_emits_identifiers() {
        let full = build_snapshot_js(false, 1500);
        assert!(full.contains("var MAX = 1500"));
        assert!(full.contains("INTERACTIVE_ONLY = false"));
        assert!(full.contains("document.body"));
        assert!(full.contains("JSON.stringify"));
        // Form-targeting identifiers added during the live drive.
        assert!(full.contains("getAttribute('name')"), "snapshot must surface the name attr");
        assert!(full.contains("node.label"), "snapshot must surface an accessible label");

        let interactive = build_snapshot_js(true, 50);
        assert!(interactive.contains("var MAX = 50"));
        assert!(interactive.contains("INTERACTIVE_ONLY = true"));
    }
}