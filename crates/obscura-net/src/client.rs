use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Method};
use tokio::sync::RwLock;
use url::Url;

use crate::cookies::CookieJar;
use crate::interceptor::{InterceptAction, RequestInterceptor};

#[derive(Debug, Clone)]
pub struct Response {
    pub url: Url,
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub redirected_from: Vec<Url>,
}

impl Response {
    pub fn text(&self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.body.clone())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_lowercase()).map(|s| s.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn is_html(&self) -> bool {
        self.content_type()
            .map(|ct| ct.contains("text/html"))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
pub struct RequestInfo {
    pub url: Url,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub resource_type: ResourceType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceType {
    Document,
    Script,
    Stylesheet,
    Image,
    Font,
    Xhr,
    Fetch,
    Other,
}

pub type RequestCallback = Arc<dyn Fn(&RequestInfo) + Send + Sync>;
pub type ResponseCallback = Arc<dyn Fn(&RequestInfo, &Response) + Send + Sync>;

/// Maximum response body size (post-decompression) we will buffer. Guards against
/// unbounded downloads and gzip/brotli decompression bombs.
pub(crate) const MAX_BODY_BYTES: usize = 50 * 1024 * 1024; // 50 MiB

/// When true, the SSRF guards allow private/internal/loopback hosts. Off by default; the
/// operator opts in explicitly (CLI `--allow-private`) for scraping internal services.
static ALLOW_PRIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_allow_private(allow: bool) {
    ALLOW_PRIVATE.store(allow, std::sync::atomic::Ordering::Relaxed);
}

fn allow_private() -> bool {
    ALLOW_PRIVATE.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn validate_url(url: &Url) -> Result<(), ObscuraNetError> {
    let scheme = url.scheme();
    // Only http/https. `file://` is intentionally NOT allowed: this client serves URLs
    // that may originate from untrusted pages/agents, and `file://` would be arbitrary
    // local-file read.
    if scheme != "http" && scheme != "https" {
        return Err(ObscuraNetError::Network(format!(
            "Forbidden URL scheme '{}' - only http and https are allowed",
            scheme
        )));
    }

    // Operator opt-in: allow private/internal/loopback hosts (file:// stays blocked).
    if allow_private() {
        return Ok(());
    }

    // Reject literal internal/reserved IP addresses up front. Domain hosts are additionally
    // checked against their *resolved* IPs in `validate_resolved_host` before connecting.
    match url.host() {
        Some(url::Host::Ipv4(ip)) => {
            if is_forbidden_ipv4(ip) {
                return Err(ObscuraNetError::Network(format!(
                    "Access to private/internal IP address {} is not allowed",
                    ip
                )));
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if is_forbidden_ipv6(ip) {
                return Err(ObscuraNetError::Network(format!(
                    "Access to private/internal IPv6 address {} is not allowed",
                    ip
                )));
            }
        }
        Some(url::Host::Domain(domain)) => {
            let lower_domain = domain.to_lowercase();
            if lower_domain == "localhost" || lower_domain.ends_with(".localhost") {
                return Err(ObscuraNetError::Network(format!(
                    "Access to localhost domain '{}' is not allowed",
                    domain
                )));
            }
        }
        None => {}
    }

    Ok(())
}

/// True if an IP is loopback/private/link-local/reserved and must never be reached by a
/// page- or agent-supplied URL (SSRF guard). Covers the cloud-metadata endpoint
/// (169.254.169.254 is link-local), CGNAT, the 0.0.0.0/8 "this network" block, IPv4-mapped
/// IPv6, and IPv6 unique-local.
fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_loopback()                              // 127.0.0.0/8
        || ip.is_private()                        // 10/8, 172.16/12, 192.168/16
        || ip.is_link_local()                     // 169.254/16 (incl. 169.254.169.254 metadata)
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()                    // 0.0.0.0
        || o[0] == 0                              // 0.0.0.0/8 "this network"
        || (o[0] == 100 && (o[1] & 0xc0) == 64)   // 100.64.0.0/10 CGNAT
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    // Unwrap IPv4-mapped addresses (::ffff:a.b.c.d) and apply the v4 rules.
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(mapped);
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_unicast_link_local()
        || (ip.segments()[0] & 0xfe00) == 0xfc00  // fc00::/7 unique-local
}

/// Resolve a domain host and reject if ANY resolved address is internal. Blocks
/// "evil.com -> 169.254.169.254 / 10.x" SSRF that a string-only host check misses.
///
/// NOTE: a determined attacker can still DNS-rebind between this check and reqwest's own
/// resolution at connect time (TOCTOU). Fully closing that requires a custom connection-time
/// resolver/connector; this check covers the common, non-adversarial-DNS case.
pub async fn validate_resolved_host(url: &Url) -> Result<(), ObscuraNetError> {
    if allow_private() {
        return Ok(());
    }
    if let Some(url::Host::Domain(host)) = url.host() {
        let host_owned = host.to_string();
        let port = url.port_or_known_default().unwrap_or(443);
        let mut resolved_any = false;
        let addrs = tokio::net::lookup_host((host_owned.as_str(), port))
            .await
            .map_err(|e| {
                ObscuraNetError::Network(format!("DNS resolution failed for {}: {}", host_owned, e))
            })?;
        for addr in addrs {
            resolved_any = true;
            if is_forbidden_ip(addr.ip()) {
                return Err(ObscuraNetError::Network(format!(
                    "Host '{}' resolves to forbidden internal address {}",
                    host_owned,
                    addr.ip()
                )));
            }
        }
        if !resolved_any {
            return Err(ObscuraNetError::Network(format!(
                "Host '{}' did not resolve to any address",
                host_owned
            )));
        }
    }
    Ok(())
}

pub struct ObscuraHttpClient {
    client: tokio::sync::OnceCell<Client>,
    proxy_url: Option<String>,
    pub cookie_jar: Arc<CookieJar>,
    pub user_agent: RwLock<String>,
    pub extra_headers: RwLock<HashMap<String, String>>,
    pub interceptor: RwLock<Option<Box<dyn RequestInterceptor + Send + Sync>>>,
    pub on_request: RwLock<Vec<RequestCallback>>,
    pub on_response: RwLock<Vec<ResponseCallback>>,
    pub timeout: Duration,
    pub in_flight: Arc<std::sync::atomic::AtomicU32>,
    /// Monotonic count of requests ever started. Used by networkidle to detect a new request
    /// firing during the quiet window (so the idle timer resets instead of resolving early).
    pub requests_started: Arc<std::sync::atomic::AtomicU64>,
    pub block_trackers: bool,
}

impl ObscuraHttpClient {
    pub fn new() -> Self {
        Self::with_cookie_jar(Arc::new(CookieJar::new()))
    }

    pub fn with_cookie_jar(cookie_jar: Arc<CookieJar>) -> Self {
        Self::with_options(cookie_jar, None)
    }

    pub fn with_options(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        ObscuraHttpClient {
            client: tokio::sync::OnceCell::new(),
            proxy_url: proxy_url.map(|s| s.to_string()),
            cookie_jar,
            user_agent: RwLock::new(
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36".to_string(),
            ),
            extra_headers: RwLock::new(HashMap::new()),
            interceptor: RwLock::new(None),
            on_request: RwLock::new(Vec::new()),
            on_response: RwLock::new(Vec::new()),
            in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            requests_started: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            timeout: Duration::from_secs(30),
            block_trackers: false,
        }
    }

    async fn get_client(&self) -> &Client {
        self.client.get_or_init(|| async {
            let mut builder = Client::builder()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(30))
                .connect_timeout(Duration::from_secs(10))
                .danger_accept_invalid_certs(false)
;

            if let Some(ref proxy) = self.proxy_url {
                if let Ok(p) = reqwest::Proxy::all(proxy.as_str()) {
                    builder = builder.proxy(p);
                }
            }

            builder.build().expect("failed to build HTTP client")
        }).await
    }

    pub async fn fetch(&self, url: &Url) -> Result<Response, ObscuraNetError> {
        self.fetch_with_method(Method::GET, url, None).await
    }

    pub async fn post_form(&self, url: &Url, body: &str) -> Result<Response, ObscuraNetError> {
        self.fetch_with_method(Method::POST, url, Some(body.as_bytes().to_vec())).await
    }

    pub async fn fetch_with_method(
        &self,
        initial_method: Method,
        url: &Url,
        initial_body: Option<Vec<u8>>,
    ) -> Result<Response, ObscuraNetError> {
        validate_url(url)?;
        validate_resolved_host(url).await?;

        let mut method = initial_method;
        let mut body = initial_body;
        if self.block_trackers {
            if let Some(host) = url.host_str() {
                if crate::blocklist::is_blocked(host) {
                    tracing::debug!("Blocked tracker: {}", url);
                    return Ok(Response {
                        status: 0,
                        url: url.clone(),
                        headers: HashMap::new(),
                        body: Vec::new(),
                        redirected_from: Vec::new(),
                    });
                }
            }
        }

        let mut current_url = url.clone();
        let mut redirects = Vec::new();
        let max_redirects = 20;

        for _redirect_count in 0..max_redirects {
            let request_info = RequestInfo {
                url: current_url.clone(),
                method: method.to_string(),
                headers: self.extra_headers.read().await.clone(),
                resource_type: ResourceType::Document,
            };

            if let Some(interceptor) = self.interceptor.read().await.as_ref() {
                match interceptor.intercept(&request_info).await {
                    InterceptAction::Continue => {}
                    InterceptAction::Block => {
                        return Err(ObscuraNetError::Blocked(current_url.to_string()));
                    }
                    InterceptAction::Fulfill(response) => {
                        return Ok(response);
                    }
                    InterceptAction::ModifyHeaders(headers) => {
                        let mut extra = self.extra_headers.write().await;
                        extra.extend(headers);
                    }
                }
            }

            for cb in self.on_request.read().await.iter() {
                cb(&request_info);
            }

            let ua = self.user_agent.read().await.clone();
            let mut headers = HeaderMap::new();
            headers.insert(USER_AGENT, HeaderValue::from_str(&ua).unwrap_or_else(|_| {
                HeaderValue::from_static("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36")
            }));
            headers.insert(
                reqwest::header::ACCEPT,
                HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7"),
            );
            headers.insert(
                reqwest::header::ACCEPT_LANGUAGE,
                HeaderValue::from_static("en-US,en;q=0.9"),
            );
            headers.insert(
                HeaderName::from_static("sec-ch-ua"),
                HeaderValue::from_static("\"Chromium\";v=\"145\", \"Not;A=Brand\";v=\"24\", \"Google Chrome\";v=\"145\""),
            );
            headers.insert(
                HeaderName::from_static("sec-ch-ua-mobile"),
                HeaderValue::from_static("?0"),
            );
            headers.insert(
                HeaderName::from_static("sec-ch-ua-platform"),
                HeaderValue::from_static("\"Linux\""),
            );
            headers.insert(
                HeaderName::from_static("sec-fetch-dest"),
                HeaderValue::from_static("document"),
            );
            headers.insert(
                HeaderName::from_static("sec-fetch-mode"),
                HeaderValue::from_static("navigate"),
            );
            headers.insert(
                HeaderName::from_static("sec-fetch-site"),
                HeaderValue::from_static("none"),
            );
            headers.insert(
                HeaderName::from_static("sec-fetch-user"),
                HeaderValue::from_static("?1"),
            );
            headers.insert(
                HeaderName::from_static("upgrade-insecure-requests"),
                HeaderValue::from_static("1"),
            );

            let cookie_header = self.cookie_jar.get_cookie_header(&current_url);
            if !cookie_header.is_empty() {
                if let Ok(val) = HeaderValue::from_str(&cookie_header) {
                    headers.insert(reqwest::header::COOKIE, val);
                }
            }

            // On a cross-origin redirect, don't replay credential-bearing headers to the new
            // origin (browsers strip Authorization/Cookie when the host changes).
            let cross_origin = current_url.host_str() != url.host_str();
            for (k, v) in self.extra_headers.read().await.iter() {
                if cross_origin {
                    let kl = k.to_ascii_lowercase();
                    if kl == "authorization" || kl == "proxy-authorization" || kl == "cookie" {
                        continue;
                    }
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    headers.insert(name, val);
                }
            }

            let mut req_builder = self.get_client().await.request(method.clone(), current_url.as_str())
                .headers(headers);

            if let Some(ref b) = body {
                if method == Method::POST {
                    req_builder = req_builder.header(
                        reqwest::header::CONTENT_TYPE,
                        "application/x-www-form-urlencoded",
                    );
                }
                req_builder = req_builder.body(b.clone());
            }

            self.in_flight.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.requests_started.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut resp = req_builder.send().await.map_err(|e| {
                self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                ObscuraNetError::Network(format!("{}: {}", current_url, e))
            })?;
            self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);

            let status = resp.status();

            for val in resp.headers().get_all(reqwest::header::SET_COOKIE) {
                if let Ok(s) = val.to_str() {
                    self.cookie_jar.set_cookie(s, &current_url);
                }
            }

            let response_headers: HashMap<String, String> = resp
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_lowercase(), v.to_str().unwrap_or("").to_string()))
                .collect();

            if status.is_redirection() {
                if let Some(location) = resp.headers().get(reqwest::header::LOCATION) {
                    let location_str = location.to_str().map_err(|_| {
                        ObscuraNetError::Network("Invalid redirect Location header".into())
                    })?;
                    let next_url = current_url.join(location_str).map_err(|e| {
                        ObscuraNetError::Network(format!("Invalid redirect URL: {}", e))
                    })?;
                    validate_url(&next_url)?;
                    validate_resolved_host(&next_url).await?;
                    redirects.push(current_url.clone());
                    current_url = next_url;
                    if status == reqwest::StatusCode::MOVED_PERMANENTLY
                        || status == reqwest::StatusCode::FOUND
                        || status == reqwest::StatusCode::SEE_OTHER
                    {
                        method = Method::GET;
                        body = None;
                    }
                    continue;
                }
            }

            // Reject early if the declared length already exceeds the cap.
            if let Some(len) = resp.content_length() {
                if len > MAX_BODY_BYTES as u64 {
                    return Err(ObscuraNetError::Network(format!(
                        "Response body too large: {} bytes (cap {} bytes)",
                        len, MAX_BODY_BYTES
                    )));
                }
            }
            // Stream the (decompressed) body and enforce the cap as we go, so a
            // gzip/brotli bomb or a chunked response with no Content-Length can't OOM us.
            let mut body_bytes: Vec<u8> = Vec::new();
            loop {
                match resp.chunk().await.map_err(|e| {
                    ObscuraNetError::Network(format!("Failed to read body: {}", e))
                })? {
                    Some(chunk) => {
                        if body_bytes.len() + chunk.len() > MAX_BODY_BYTES {
                            return Err(ObscuraNetError::Network(format!(
                                "Response body exceeded {} byte cap",
                                MAX_BODY_BYTES
                            )));
                        }
                        body_bytes.extend_from_slice(&chunk);
                    }
                    None => break,
                }
            }

            let response = Response {
                url: current_url,
                status: status.as_u16(),
                headers: response_headers,
                body: body_bytes,
                redirected_from: redirects,
            };

            for cb in self.on_response.read().await.iter() {
                cb(&request_info, &response);
            }

            return Ok(response);
        }

        Err(ObscuraNetError::TooManyRedirects(current_url.to_string()))
    }

    pub async fn set_user_agent(&self, ua: &str) {
        *self.user_agent.write().await = ua.to_string();
    }

    pub async fn set_extra_headers(&self, headers: HashMap<String, String>) {
        *self.extra_headers.write().await = headers;
    }

    pub fn total_requests_started(&self) -> u64 {
        self.requests_started.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn active_requests(&self) -> u32 {
        self.in_flight.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn is_network_idle(&self) -> bool {
        self.active_requests() == 0
    }
}

impl Default for ObscuraHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ObscuraNetError {
    #[error("Network error: {0}")]
    Network(String),

    #[error("Too many redirects: {0}")]
    TooManyRedirects(String),

    #[error("Request blocked: {0}")]
    Blocked(String),
}
