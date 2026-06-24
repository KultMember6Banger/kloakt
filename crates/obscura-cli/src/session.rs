//! `kloakt session` — the CLIENT side of persistent agent sessions.
//!
//! This is a small CDP websocket client that drives the long-lived
//! `kloakt serve` daemon. A "session" is a NAMED `BrowserContext` the daemon
//! keeps alive in memory; its cookie jar AND its pages persist across
//! reconnects until `Session.close`. Because the daemon keeps each page
//! (keyed by targetId) alive, the client only has to remember that targetId
//! to re-drive THE SAME page across separate CLI invocations — preserving the
//! page's JS/DOM state, not just cookies.
//!
//! Client state lives in `~/.kloakt/sessions/<name>.json`:
//!   { "port": <u16>, "target_id": "<id>" }
//! The deterministic page-scoped sessionId is always `<target_id>-session`.
//!
//! The daemon contract (see crates/obscura-cdp/src/domains/{session,target}.rs):
//!   - Session.open  { name }                       -> { name, browserContextId }   (processor-routed, NO sessionId)
//!   - Session.close { name }                       -> { ok }                        (processor-routed)
//!   - Session.list  {}                             -> { sessions: [...] }           (processor-routed)
//!   - Target.createTarget { url?, browserContextName } -> { targetId }             (processor-routed)
//!   - Target.closeTarget  { targetId }             -> closes just that page
//!   - PAGE-SCOPED (carry sessionId = "<targetId>-session"):
//!       Page.navigate { url }
//!       Runtime.evaluate { expression, returnByValue:true } -> { result:{ result:{ value } } }

use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use crate::build_snapshot_js;

/// Persisted per-session client state so separate CLI invocations reconnect to
/// the SAME daemon page.
#[derive(Debug, Serialize, Deserialize)]
struct SessionState {
    port: u16,
    target_id: String,
}

fn sessions_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".kloakt").join("sessions")
}

fn state_path(name: &str) -> PathBuf {
    sessions_dir().join(format!("{}.json", name))
}

fn save_state(name: &str, state: &SessionState) -> anyhow::Result<()> {
    let dir = sessions_dir();
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(state)?;
    std::fs::write(state_path(name), json)?;
    Ok(())
}

fn load_state(name: &str) -> anyhow::Result<SessionState> {
    let path = state_path(name);
    let data = std::fs::read_to_string(&path).map_err(|_| {
        anyhow::anyhow!(
            "No saved session '{}'. Run `kloakt session open {}` first.",
            name,
            name
        )
    })?;
    let state: SessionState = serde_json::from_str(&data)
        .map_err(|e| anyhow::anyhow!("Corrupt session state for '{}': {}", name, e))?;
    Ok(state)
}

fn delete_state(name: &str) {
    let _ = std::fs::remove_file(state_path(name));
}

/// The page-scoped sessionId the daemon expects: deterministic from the targetId.
fn session_id_for(target_id: &str) -> String {
    format!("{}-session", target_id)
}

/// JSON-encode a string for safe embedding inside a JS source literal (mirrors
/// the `js_str` helper in build_schema_js — prevents selector/text injection).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// A minimal CDP websocket client. Sends JSON-RPC frames with a monotonic id and
/// reads frames until the matching response arrives, skipping event frames.
struct CdpClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    port: u16,
}

impl CdpClient {
    /// Connect to a running daemon: HTTP GET /json/version to discover the
    /// websocket URL, then open that websocket.
    async fn connect(port: u16) -> anyhow::Result<Self> {
        let ws_url = fetch_ws_url(port).await.map_err(|_| {
            anyhow::anyhow!(
                "No kloakt daemon on port {}. Start one with: kloakt serve --port {}",
                port,
                port
            )
        })?;

        let (ws, _resp) = connect_async(&ws_url).await.map_err(|e| {
            anyhow::anyhow!(
                "No kloakt daemon on port {}. Start one with: kloakt serve --port {} ({})",
                port,
                port,
                e
            )
        })?;

        Ok(CdpClient {
            ws,
            next_id: 1,
            port,
        })
    }

    /// Send a JSON-RPC command and await its matching response. `session_id`
    /// routes page-scoped commands; pass `None` for processor-routed ones
    /// (Session.*, Target.*). Returns the response's `result` value.
    async fn call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;

        let mut req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            req["sessionId"] = json!(sid);
        }

        self.ws
            .send(Message::Text(req.to_string().into()))
            .await
            .map_err(|e| anyhow::anyhow!("Failed to send CDP request: {}", e))?;

        // Read frames until we see the response matching our id. Event frames
        // (no "id") and responses to other ids are skipped.
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(60), self.ws.next())
                .await
                .map_err(|_| {
                    anyhow::anyhow!("Timed out waiting for response to {} from daemon", method)
                })?;

            let msg = match msg {
                Some(Ok(m)) => m,
                Some(Err(e)) => {
                    anyhow::bail!("WebSocket error from daemon on port {}: {}", self.port, e)
                }
                None => anyhow::bail!(
                    "Daemon on port {} closed the connection unexpectedly",
                    self.port
                ),
            };

            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).to_string(),
                Message::Close(_) => {
                    anyhow::bail!("Daemon on port {} closed the connection", self.port)
                }
                _ => continue,
            };

            let frame: Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => continue,
            };

            // Event frames carry no "id" — skip them.
            let frame_id = match frame.get("id").and_then(|v| v.as_u64()) {
                Some(i) => i,
                None => continue,
            };
            if frame_id != id {
                continue;
            }

            if let Some(err) = frame.get("error") {
                let m = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown error");
                anyhow::bail!("CDP {} failed: {}", method, m);
            }

            return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Evaluate a JS expression in the page bound to `session_id` and return the
    /// raw JS value. Daemon shape: { result: { result: { value: <JS value> } } };
    /// the outer `result` is stripped by `call`, so we dig `result.value`.
    async fn evaluate(&mut self, session_id: &str, expression: &str) -> anyhow::Result<Value> {
        let res = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true }),
                Some(session_id),
            )
            .await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }
}

/// Discover the browser websocket URL via a raw HTTP/1.1 GET /json/version.
/// Avoids pulling in reqwest; obscura-cli has no HTTP client of its own.
async fn fetch_ws_url(port: u16) -> anyhow::Result<String> {
    let addr = format!("127.0.0.1:{}", port);
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
        .await
        .map_err(|_| anyhow::anyhow!("connect timed out"))??;

    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        port
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;

    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf))
        .await
        .map_err(|_| anyhow::anyhow!("read timed out"))??;

    let text = String::from_utf8_lossy(&buf);
    // Split headers from body at the blank line; the body is the JSON document.
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(&text);
    let json: Value = serde_json::from_str(body.trim())
        .map_err(|e| anyhow::anyhow!("bad /json/version response: {}", e))?;

    json.get("webSocketDebuggerUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow::anyhow!("no webSocketDebuggerUrl in /json/version"))
}

fn print_json(value: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// `kloakt session open <name> [--port] [--url]`
pub async fn open(name: &str, port: u16, url: Option<&str>) -> anyhow::Result<()> {
    let mut client = CdpClient::connect(port).await?;

    // Idempotent: create-or-return the named context (cookie jar persists).
    client
        .call("Session.open", json!({ "name": name }), None)
        .await?;

    // Bind a fresh page to the named session's context.
    let nav_url = url.unwrap_or("about:blank");
    let res = client
        .call(
            "Target.createTarget",
            json!({ "url": nav_url, "browserContextName": name }),
            None,
        )
        .await?;
    let target_id = res
        .get("targetId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("daemon did not return a targetId"))?
        .to_string();

    let state = SessionState {
        port,
        target_id: target_id.clone(),
    };
    save_state(name, &state)?;

    print_json(&json!({
        "name": name,
        "target_id": target_id,
        "url": nav_url,
        "port": port,
    }))
}

/// `kloakt session nav <name> <url>`
pub async fn nav(name: &str, url: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    client
        .call("Page.navigate", json!({ "url": url }), Some(&sid))
        .await?;

    print_json(&json!({ "ok": true, "url": url }))
}

/// `kloakt session eval <name> <expression>` — print the raw JS value.
pub async fn eval(name: &str, expression: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    let value = client.evaluate(&sid, expression).await?;
    print_json(&value)
}

/// `kloakt session text <name>` — print document.body.innerText.
pub async fn text(name: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    let value = client
        .evaluate(&sid, "document.body ? document.body.innerText : ''")
        .await?;
    match value {
        Value::String(s) => println!("{}", s),
        other => println!("{}", other),
    }
    Ok(())
}

/// `kloakt session snapshot <name> [--interactive] [--max-nodes N]`
pub async fn snapshot(name: &str, interactive: bool, max_nodes: usize) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    // Reuse the shared snapshot JS builder. It returns JSON.stringify(out), so
    // the JS value comes back as a string we parse into the node array.
    let js = build_snapshot_js(interactive, max_nodes);
    let value = client.evaluate(&sid, &js).await?;
    let nodes = match value {
        Value::String(s) => {
            serde_json::from_str::<Value>(&s).unwrap_or_else(|_| Value::Array(vec![]))
        }
        other => other,
    };
    let count = nodes.as_array().map(|a| a.len()).unwrap_or(0);

    // Surface url/title alongside the nodes (best-effort; ignore eval failures).
    let url = client
        .evaluate(&sid, "location.href")
        .await
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();
    let title = client
        .evaluate(&sid, "document.title")
        .await
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default();

    print_json(&json!({
        "url": url,
        "title": title,
        "count": count,
        "nodes": nodes,
    }))
}

/// `kloakt session click <name> <selector>`
pub async fn click(name: &str, selector: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    let sel = js_str(selector);
    let expr = format!(
        "(function(){{var e=document.querySelector({sel});if(!e)return false;e.scrollIntoView();e.click();return true;}})()",
        sel = sel
    );
    let value = client.evaluate(&sid, &expr).await?;
    let clicked = value.as_bool().unwrap_or(false);
    print_json(&json!({ "clicked": clicked }))
}

/// `kloakt session type <name> <selector> <text>`
pub async fn type_text(name: &str, selector: &str, text: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let sid = session_id_for(&state.target_id);
    let mut client = CdpClient::connect(state.port).await?;

    let sel = js_str(selector);
    let val = js_str(text);
    let expr = format!(
        "(function(){{var e=document.querySelector({sel});if(!e)return false;e.focus();e.value={val};\
e.dispatchEvent(new Event('input',{{bubbles:true}}));\
e.dispatchEvent(new Event('change',{{bubbles:true}}));return true;}})()",
        sel = sel,
        val = val
    );
    let value = client.evaluate(&sid, &expr).await?;
    let ok = value.as_bool().unwrap_or(false);
    print_json(&json!({ "ok": ok }))
}

/// `kloakt session list [--port]`
pub async fn list(port: u16) -> anyhow::Result<()> {
    let mut client = CdpClient::connect(port).await?;
    let res = client.call("Session.list", json!({}), None).await?;
    let sessions = res.get("sessions").cloned().unwrap_or(Value::Array(vec![]));
    print_json(&json!({ "sessions": sessions }))
}

/// `kloakt session close <name>` — close the daemon session and delete state.
pub async fn close(name: &str) -> anyhow::Result<()> {
    let state = load_state(name)?;
    let mut client = CdpClient::connect(state.port).await?;
    let res = client.call("Session.close", json!({ "name": name }), None).await?;
    let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    delete_state(name);
    print_json(&json!({ "ok": ok }))
}
