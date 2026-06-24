use std::collections::HashMap;
use std::sync::RwLock;

pub struct RobotsCache {
    cache: RwLock<HashMap<String, RobotsRules>>,
}

#[derive(Debug, Clone)]
struct RobotsRules {
    disallowed: Vec<String>,
    allowed: Vec<String>,
}

impl RobotsCache {
    pub fn new() -> Self {
        RobotsCache {
            cache: RwLock::new(HashMap::new()),
        }
    }

    pub fn parse_and_store(&self, domain: &str, body: &str, our_agent: &str) {
        let rules = parse_robots_txt(body, our_agent);
        self.cache.write().unwrap().insert(domain.to_string(), rules);
    }

    pub fn is_allowed(&self, domain: &str, path: &str) -> bool {
        let cache = self.cache.read().unwrap();
        let rules = match cache.get(domain) {
            Some(r) => r,
            None => return true,
        };

        for pattern in &rules.allowed {
            if path_matches(path, pattern) {
                return true;
            }
        }

        for pattern in &rules.disallowed {
            if path_matches(path, pattern) {
                return false;
            }
        }

        true
    }
}

impl Default for RobotsCache {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_robots_txt(body: &str, our_agent: &str) -> RobotsRules {
    let our = our_agent.to_lowercase();
    let mut disallowed = Vec::new();
    let mut allowed = Vec::new();

    // A group is one-or-more consecutive User-agent lines followed by rule lines. The group
    // applies if ANY of its user-agents matches us (so `User-agent: *` + `User-agent: Yandex`
    // heading the same block still applies to us via `*`). A User-agent line that follows
    // rule lines begins a new group.
    let mut group_applies = false;
    let mut started_rules = false;

    for line in body.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = match line.split_once(':') {
            Some((k, v)) => (k.trim().to_lowercase(), v.trim().to_string()),
            None => continue,
        };

        match key.as_str() {
            "user-agent" => {
                if started_rules {
                    // New group begins.
                    group_applies = false;
                    started_rules = false;
                }
                let agent = value.to_lowercase();
                if agent == "*" || our.contains(&agent) || agent.contains(&our) {
                    group_applies = true;
                }
            }
            "disallow" => {
                started_rules = true;
                if group_applies && !value.is_empty() {
                    disallowed.push(value);
                }
            }
            "allow" => {
                started_rules = true;
                if group_applies && !value.is_empty() {
                    allowed.push(value);
                }
            }
            _ => {}
        }
    }

    RobotsRules { disallowed, allowed }
}

fn path_matches(path: &str, pattern: &str) -> bool {
    if pattern.ends_with('*') {
        path.starts_with(&pattern[..pattern.len() - 1])
    } else if pattern.ends_with('$') {
        path == &pattern[..pattern.len() - 1]
    } else {
        path.starts_with(pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_basic_robots() {
        let body = "User-agent: *\nDisallow: /private/\nDisallow: /admin\nAllow: /admin/public\n";
        let cache = RobotsCache::new();
        cache.parse_and_store("example.com", body, "Obscura");
        assert!(cache.is_allowed("example.com", "/"));
        assert!(cache.is_allowed("example.com", "/page"));
        assert!(!cache.is_allowed("example.com", "/private/secret"));
        assert!(!cache.is_allowed("example.com", "/admin"));
        assert!(cache.is_allowed("example.com", "/admin/public"));
    }

    #[test]
    fn test_no_rules_means_allowed() {
        let cache = RobotsCache::new();
        assert!(cache.is_allowed("unknown.com", "/anything"));
    }

    #[test]
    fn test_multiple_user_agents_one_group() {
        // Two consecutive User-agent lines (the Google robots.txt shape) head one rule block;
        // the rules must apply to us via the '*' line even though 'Yandex' doesn't match.
        let body = "User-agent: *\nUser-agent: Yandex\nDisallow: /search\nAllow: /search/about\n";
        let cache = RobotsCache::new();
        cache.parse_and_store("example.com", body, "kloakt");
        assert!(!cache.is_allowed("example.com", "/search"));
        assert!(cache.is_allowed("example.com", "/search/about"));
        assert!(cache.is_allowed("example.com", "/other"));
    }

    #[test]
    fn test_specific_group_not_applied_to_us() {
        // A Googlebot-only group must not affect a different crawler.
        let body = "User-agent: Googlebot\nDisallow: /no-bots\n\nUser-agent: *\nDisallow: /everyone\n";
        let cache = RobotsCache::new();
        cache.parse_and_store("example.com", body, "kloakt");
        assert!(cache.is_allowed("example.com", "/no-bots"));
        assert!(!cache.is_allowed("example.com", "/everyone"));
    }

    #[test]
    fn test_disallow_all() {
        let body = "User-agent: *\nDisallow: /\n";
        let cache = RobotsCache::new();
        cache.parse_and_store("blocked.com", body, "Obscura");
        assert!(!cache.is_allowed("blocked.com", "/"));
        assert!(!cache.is_allowed("blocked.com", "/page"));
    }
}
