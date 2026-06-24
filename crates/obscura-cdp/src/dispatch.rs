use std::collections::HashMap;
use std::sync::Arc;

use obscura_browser::{BrowserContext, Page};
use obscura_js::ops::{InterceptResolution, InterceptedRequest};
use serde_json::json;

use crate::domains;
use crate::domains::fetch::FetchInterceptState;
use crate::types::{CdpEvent, CdpRequest, CdpResponse};

pub struct CdpContext {
    pub pages: Vec<Page>,
    pub sessions: HashMap<String, String>, // session_id -> page_id
    pub pending_events: Vec<CdpEvent>,
    pub default_context: Arc<BrowserContext>,
    // Named, long-lived browser contexts ("sessions"). Each keeps its own
    // Arc<CookieJar> and HTTP client, so cookies + auth state survive across
    // multiple short-lived client connections. Keyed by the caller-supplied
    // name (e.g. "login-acme"). Pages created against a named context share
    // its cookie jar; pages created without a name use `default_context`.
    pub named_contexts: HashMap<String, Arc<BrowserContext>>,
    // Options remembered so named contexts inherit the daemon's proxy/stealth.
    proxy: Option<String>,
    stealth: bool,
    page_counter: u32,
    pub preload_scripts: Vec<(String, String)>, // (identifier, source)
    pub preload_counter: u32,
    // World names registered via Page.createIsolatedWorld. After every
    // navigation Obscura clears execution contexts (via
    // Runtime.executionContextsCleared) and must re-emit a
    // Runtime.executionContextCreated for each registered world, otherwise
    // Playwright/Puppeteer hang waiting for their utility world to come
    // back. Stored as plain Strings (not by-page) — for now we only model
    // a single page in CdpContext anyway.
    pub isolated_worlds: Vec<String>,
    pub fetch_intercept: FetchInterceptState,
    pub intercept_tx: Option<tokio::sync::mpsc::UnboundedSender<InterceptedRequest>>,
}

impl CdpContext {
    pub fn new() -> Self {
        Self::new_with_options(None, false)
    }

    pub fn new_with_proxy(proxy: Option<String>) -> Self {
        Self::new_with_options(proxy, false)
    }

    pub fn new_with_options(proxy: Option<String>, stealth: bool) -> Self {
        let default_context = Arc::new(BrowserContext::with_options(
            "default".to_string(),
            proxy.clone(),
            stealth,
        ));
        CdpContext {
            pages: Vec::new(),
            sessions: HashMap::new(),
            pending_events: Vec::new(),
            default_context,
            named_contexts: HashMap::new(),
            proxy,
            stealth,
            page_counter: 0,
            preload_scripts: Vec::new(),
            preload_counter: 0,
            fetch_intercept: FetchInterceptState::new(),
            intercept_tx: None,
            isolated_worlds: Vec::new(),
        }
    }

    pub fn create_page(&mut self) -> String {
        self.create_page_in(self.default_context.clone())
    }

    /// Create a page bound to the given browser context (shared cookie jar / HTTP client).
    pub fn create_page_in(&mut self, context: Arc<BrowserContext>) -> String {
        self.page_counter += 1;
        let page_id = format!("page-{}", self.page_counter);
        let mut page = Page::new(page_id.clone(), context);
        page.navigate_blank();
        self.pages.push(page);
        page_id
    }

    /// Get the Arc<BrowserContext> for a named session, creating it if needed.
    /// The returned context persists in `named_contexts` until `close_named_context`.
    pub fn get_or_create_named_context(&mut self, name: &str) -> Arc<BrowserContext> {
        if let Some(ctx) = self.named_contexts.get(name) {
            return ctx.clone();
        }
        // Use the daemon's proxy/stealth so named sessions behave like default.
        // The context id is the caller-supplied name, which surfaces as
        // browserContextId in Target/Session responses.
        let context = Arc::new(BrowserContext::with_options(
            name.to_string(),
            self.proxy.clone(),
            self.stealth,
        ));
        self.named_contexts.insert(name.to_string(), context.clone());
        context
    }

    /// Look up an existing named context without creating one.
    pub fn get_named_context(&self, name: &str) -> Option<Arc<BrowserContext>> {
        self.named_contexts.get(name).cloned()
    }

    /// Resolve a named context by its name OR by its browserContextId (same value here).
    pub fn find_named_context(&self, name_or_id: &str) -> Option<Arc<BrowserContext>> {
        if let Some(c) = self.named_contexts.get(name_or_id) {
            return Some(c.clone());
        }
        self.named_contexts
            .values()
            .find(|c| c.id == name_or_id)
            .cloned()
    }

    /// Names of all open named contexts (sessions).
    pub fn list_named_contexts(&self) -> Vec<String> {
        self.named_contexts.keys().cloned().collect()
    }

    /// Drop a named context: removes its pages, sessions and cookie jar.
    /// Returns true if a context with that name existed.
    pub fn close_named_context(&mut self, name: &str) -> bool {
        let context = match self.named_contexts.remove(name) {
            Some(c) => c,
            None => return false,
        };
        // Clear cookies eagerly (other Arc clones held by in-flight pages would
        // otherwise keep the jar alive).
        context.cookie_jar.clear();
        // Remove every page bound to this context and any sessions pointing at them.
        let context_id = context.id.clone();
        let removed_page_ids: Vec<String> = self
            .pages
            .iter()
            .filter(|p| p.context.id == context_id)
            .map(|p| p.id.clone())
            .collect();
        self.pages.retain(|p| p.context.id != context_id);
        self.sessions
            .retain(|_, page_id| !removed_page_ids.contains(page_id));
        true
    }

    pub fn get_page(&self, id: &str) -> Option<&Page> {
        self.pages.iter().find(|p| p.id == id)
    }

    pub fn get_page_mut(&mut self, id: &str) -> Option<&mut Page> {
        self.pages.iter_mut().find(|p| p.id == id)
    }

    pub fn remove_page(&mut self, id: &str) {
        self.pages.retain(|p| p.id != id);
        self.sessions.retain(|_, v| v != id);
    }

    pub fn get_session_page(&self, session_id: &Option<String>) -> Option<&Page> {
        let page_id = session_id
            .as_ref()
            .and_then(|sid| self.sessions.get(sid))?;
        self.get_page(page_id)
    }

    pub fn get_session_page_mut(&mut self, session_id: &Option<String>) -> Option<&mut Page> {
        let page_id = session_id
            .as_ref()
            .and_then(|sid| self.sessions.get(sid))
            .cloned()?;

        let target_has_js = self.pages.iter().any(|p| p.id == page_id && p.has_js());

        if !target_has_js {
            for page in &mut self.pages {
                if page.id != page_id && page.has_js() {
                    page.suspend_js();
                    break;
                }
            }
            if let Some(target) = self.pages.iter_mut().find(|p| p.id == page_id) {
                target.resume_js();
            }
        }

        self.get_page_mut(&page_id)
    }
}

pub async fn dispatch(req: &CdpRequest, ctx: &mut CdpContext) -> CdpResponse {
    let (domain, method) = match req.method.split_once('.') {
        Some((d, m)) => (d, m),
        None => {
            return CdpResponse::error(
                req.id,
                -32601,
                format!("Invalid method format: {}", req.method),
                req.session_id.clone(),
            );
        }
    };

    let result = match domain {
        "Target" => domains::target::handle(method, &req.params, ctx).await,
        "Session" => domains::session::handle(method, &req.params, ctx).await,
        "Browser" => domains::browser::handle(method, &req.params).await,
        "Page" => domains::page::handle(method, &req.params, ctx, &req.session_id).await,
        "DOM" => domains::dom::handle(method, &req.params, ctx, &req.session_id).await,
        "Runtime" => domains::runtime::handle(method, &req.params, ctx, &req.session_id).await,
        "Network" => domains::network::handle(method, &req.params, ctx, &req.session_id).await,
        "Fetch" => domains::fetch::handle(method, &req.params, ctx, &req.session_id).await,
        "Input" => domains::input::handle(method, &req.params, ctx, &req.session_id).await,
        "Storage" => domains::storage::handle(method, &req.params, ctx, &req.session_id).await,
        "LP" => domains::lp::handle(method, &req.params, ctx, &req.session_id).await,
        "Emulation" | "Log" | "Performance" | "Security" | "CSS"
        | "Accessibility" | "ServiceWorker" | "Inspector"
        | "Debugger" | "Profiler" | "HeapProfiler" | "Overlay" => {
            Ok(json!({}))
        }
        _ => Err(format!("Unknown domain: {}", domain)),
    };

    match result {
        Ok(value) => CdpResponse::success(req.id, value, req.session_id.clone()),
        Err(msg) => {
            tracing::warn!("CDP error for {}: {}", req.method, msg);
            CdpResponse::error(req.id, -32601, msg, req.session_id.clone())
        }
    }
}
