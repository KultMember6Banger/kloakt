#[cfg(feature = "stealth")]
use std::collections::HashMap;
#[cfg(feature = "stealth")]
use std::error::Error;
#[cfg(feature = "stealth")]
use std::sync::Arc;
#[cfg(feature = "stealth")]
use std::time::Duration;

#[cfg(feature = "stealth")]
use tokio::sync::RwLock;
#[cfg(feature = "stealth")]
use url::Url;

#[cfg(feature = "stealth")]
use crate::cookies::CookieJar;
#[cfg(feature = "stealth")]
use crate::client::{Response, ObscuraNetError};

#[cfg(feature = "stealth")]
pub const STEALTH_USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";

/// Default Accept-Language sent on stealth requests unless the caller overrides it.
#[cfg(feature = "stealth")]
pub const STEALTH_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";

/// Sec-CH-UA value consistent with the Chrome 145 UA above.
#[cfg(feature = "stealth")]
pub const STEALTH_SEC_CH_UA: &str =
    "\"Chromium\";v=\"145\", \"Google Chrome\";v=\"145\", \"Not=A?Brand\";v=\"24\"";

/// A small set of realistic Chrome 145 TLS/emulation profiles to rotate between.
/// All entries share the Chrome 145 browser fingerprint but differ in OS, which
/// changes the advertised Sec-CH-UA-Platform / User-Agent and the underlying
/// TLS ClientHello details that wreq-util derives from the emulation OS.
#[cfg(feature = "stealth")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StealthProfile {
    Chrome145Linux,
    Chrome145Windows,
    Chrome145MacOS,
}

#[cfg(feature = "stealth")]
impl StealthProfile {
    /// All profiles, in rotation order.
    pub const ALL: [StealthProfile; 3] = [
        StealthProfile::Chrome145Linux,
        StealthProfile::Chrome145Windows,
        StealthProfile::Chrome145MacOS,
    ];

    fn emulation_os(self) -> wreq_util::EmulationOS {
        match self {
            StealthProfile::Chrome145Linux => wreq_util::EmulationOS::Linux,
            StealthProfile::Chrome145Windows => wreq_util::EmulationOS::Windows,
            StealthProfile::Chrome145MacOS => wreq_util::EmulationOS::MacOS,
        }
    }

    /// User-Agent string consistent with this profile's OS.
    pub fn user_agent(self) -> &'static str {
        match self {
            StealthProfile::Chrome145Linux => STEALTH_USER_AGENT,
            StealthProfile::Chrome145Windows => {
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36"
            }
            StealthProfile::Chrome145MacOS => {
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36"
            }
        }
    }

    /// Sec-CH-UA-Platform token consistent with this profile's OS.
    pub fn ch_ua_platform(self) -> &'static str {
        match self {
            StealthProfile::Chrome145Linux => "\"Linux\"",
            StealthProfile::Chrome145Windows => "\"Windows\"",
            StealthProfile::Chrome145MacOS => "\"macOS\"",
        }
    }

    /// Pick a profile deterministically from a host, so a given site always sees
    /// a stable fingerprint across requests within the session.
    pub fn for_host(host: &str) -> StealthProfile {
        // Cheap FNV-1a so the choice is stable per host without pulling in a hasher dep.
        let mut h: u64 = 0xcbf29ce484222325;
        for b in host.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Self::ALL[(h as usize) % Self::ALL.len()]
    }
}

/// Process-wide round-robin counter used when no host-stable choice is requested.
#[cfg(feature = "stealth")]
static PROFILE_ROTATION: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(feature = "stealth")]
pub struct StealthHttpClient {
    client: wreq::Client,
    profile: StealthProfile,
    pub cookie_jar: Arc<CookieJar>,
    pub extra_headers: RwLock<HashMap<String, String>>,
    pub in_flight: Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(feature = "stealth")]
impl StealthHttpClient {
    pub fn new(cookie_jar: Arc<CookieJar>) -> Self {
        Self::with_proxy(cookie_jar, None)
    }

    pub fn with_proxy(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        // Round-robin a profile across constructions when no host hint is given.
        let n = PROFILE_ROTATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let profile = StealthProfile::ALL[n % StealthProfile::ALL.len()];
        Self::with_proxy_profile(cookie_jar, proxy_url, profile)
    }

    /// Build a stealth client pinned to a specific TLS/emulation profile.
    /// Use `StealthProfile::for_host(host)` for a per-host-stable choice.
    pub fn with_proxy_profile(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        profile: StealthProfile,
    ) -> Self {
        let cert_store = wreq::tls::CertStore::builder()
            .set_default_paths()
            .build()
            .expect("Failed to load system CA certificates");

        let emulation_opts = wreq_util::EmulationOption::builder()
            .emulation(wreq_util::Emulation::Chrome145)
            .emulation_os(profile.emulation_os())
            .build();

        let mut builder = wreq::Client::builder()
            .emulation(emulation_opts)
            .cert_store(cert_store)
            .timeout(Duration::from_secs(30))
            .redirect(wreq::redirect::Policy::none());

        if let Some(proxy) = proxy_url {
            if let Ok(p) = wreq::Proxy::all(proxy) {
                builder = builder.proxy(p);
            }
        }

        let client = builder.build().expect("failed to build wreq stealth client");

        StealthHttpClient {
            client,
            profile,
            cookie_jar,
            extra_headers: RwLock::new(HashMap::new()),
            in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }

    /// The TLS/emulation profile this client is using.
    pub fn profile(&self) -> StealthProfile {
        self.profile
    }

    pub async fn fetch(&self, url: &Url) -> Result<Response, ObscuraNetError> {
        // Same SSRF guards as the plain client: scheme allow-list, literal-IP block, and a
        // resolved-IP check (the stealth client previously performed NONE of these).
        crate::client::validate_url(url)?;
        crate::client::validate_resolved_host(url).await?;

        let mut current_url = url.clone();
        let mut redirects = Vec::new();

        for _ in 0..20 {
            let mut req = self.client.get(current_url.as_str());

            let cookie_header = self.cookie_jar.get_cookie_header(&current_url);
            if !cookie_header.is_empty() {
                req = req.header("Cookie", &cookie_header);
            }

            // Apply default Accept-Language + Client Hints consistent with the active
            // profile, but only for headers the caller did NOT explicitly supply.
            {
                let extra = self.extra_headers.read().await;
                let has = |name: &str| {
                    extra
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case(name))
                };
                if !has("accept-language") {
                    req = req.header("Accept-Language", STEALTH_ACCEPT_LANGUAGE);
                }
                if !has("sec-ch-ua") {
                    req = req.header("Sec-CH-UA", STEALTH_SEC_CH_UA);
                }
                if !has("sec-ch-ua-mobile") {
                    req = req.header("Sec-CH-UA-Mobile", "?0");
                }
                if !has("sec-ch-ua-platform") {
                    req = req.header("Sec-CH-UA-Platform", self.profile.ch_ua_platform());
                }
                for (k, v) in extra.iter() {
                    req = req.header(k.as_str(), v.as_str());
                }
            }

            self.in_flight.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut resp = req.send().await.map_err(|e| {
                self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                ObscuraNetError::Network(format!("{}: {} (source: {:?})", current_url, e, e.source()))
            })?;
            self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);

            let status = resp.status();

            for val in resp.headers().get_all("set-cookie") {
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
                if let Some(location) = resp.headers().get("location") {
                    let location_str = location.to_str().map_err(|_| {
                        ObscuraNetError::Network("Invalid redirect Location".into())
                    })?;
                    let next_url = current_url.join(location_str).map_err(|e| {
                        ObscuraNetError::Network(format!("Invalid redirect URL: {}", e))
                    })?;
                    crate::client::validate_url(&next_url)?;
                    crate::client::validate_resolved_host(&next_url).await?;
                    redirects.push(current_url.clone());
                    current_url = next_url;
                    continue;
                }
            }

            if let Some(len) = resp.content_length() {
                if len > crate::client::MAX_BODY_BYTES as u64 {
                    return Err(ObscuraNetError::Network(format!(
                        "Response body too large: {} bytes (cap {} bytes)",
                        len,
                        crate::client::MAX_BODY_BYTES
                    )));
                }
            }
            // Stream with a hard cap (guards against decompression bombs / unbounded bodies).
            let mut body: Vec<u8> = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|e| {
                ObscuraNetError::Network(format!("Failed to read body: {}", e))
            })? {
                if body.len() + chunk.len() > crate::client::MAX_BODY_BYTES {
                    return Err(ObscuraNetError::Network(format!(
                        "Response body exceeded {} byte cap",
                        crate::client::MAX_BODY_BYTES
                    )));
                }
                body.extend_from_slice(&chunk);
            }

            return Ok(Response {
                url: current_url,
                status: status.as_u16(),
                headers: response_headers,
                body,
                redirected_from: redirects,
            });
        }

        Err(ObscuraNetError::TooManyRedirects(url.to_string()))
    }

    pub async fn set_extra_headers(&self, headers: HashMap<String, String>) {
        *self.extra_headers.write().await = headers;
    }

    pub fn active_requests(&self) -> u32 {
        self.in_flight.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn is_network_idle(&self) -> bool {
        self.active_requests() == 0
    }
}

#[cfg(all(test, feature = "stealth"))]
mod stealth_profile_tests {
    use super::*;

    #[test]
    fn for_host_is_stable() {
        let a = StealthProfile::for_host("example.com");
        let b = StealthProfile::for_host("example.com");
        assert_eq!(a, b);
    }

    #[test]
    fn ch_ua_platform_matches_os() {
        assert_eq!(StealthProfile::Chrome145Linux.ch_ua_platform(), "\"Linux\"");
        assert_eq!(StealthProfile::Chrome145Windows.ch_ua_platform(), "\"Windows\"");
        assert_eq!(StealthProfile::Chrome145MacOS.ch_ua_platform(), "\"macOS\"");
    }

    #[test]
    fn user_agent_mentions_chrome_145() {
        for p in StealthProfile::ALL {
            assert!(p.user_agent().contains("Chrome/145"));
        }
    }
}
