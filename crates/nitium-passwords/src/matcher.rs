//! Bitwarden-compatible URL matching for login items.

use serde::{Deserialize, Serialize};
use url::Url;

/// Bitwarden URI match detection rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UriMatchType {
    /// Base domain (eTLD+1 approximation: last 2 labels, or 3 for common `.co.jp`-style suffixes).
    #[default]
    BaseDomain,
    /// Exact hostname + port.
    Host,
    /// Prefix match on the full URL.
    StartsWith,
    /// Exact full URL match.
    Exact,
    /// Never auto-match this URI.
    Never,
}

impl UriMatchType {
    pub fn from_bitwarden(code: Option<u32>) -> Self {
        match code {
            None | Some(0) => Self::BaseDomain,
            Some(1) => Self::Host,
            Some(2) => Self::StartsWith,
            Some(3) => Self::Exact,
            Some(5) => Self::Never,
            // Regex (4) falls back to Host for safety without pulling in a regex crate.
            _ => Self::Host,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginUri {
    pub uri: String,
    pub match_type: UriMatchType,
}

/// Returns `true` if `stored` matches the browser's current `page_url`.
pub fn uri_matches(page_url: &str, stored: &LoginUri) -> bool {
    if stored.match_type == UriMatchType::Never {
        return false;
    }
    let Ok(page) = Url::parse(page_url) else {
        return false;
    };
    if !matches!(page.scheme(), "http" | "https") {
        return false;
    }

    let raw = stored.uri.trim();
    if raw.is_empty() {
        return false;
    }

    match stored.match_type {
        UriMatchType::Exact => page_url == raw,
        UriMatchType::StartsWith => page_url.starts_with(raw),
        UriMatchType::Host => {
            let Some(item_url) = parse_lenient_url(raw) else {
                return false;
            };
            host_and_port(&page) == host_and_port(&item_url)
        }
        UriMatchType::BaseDomain => {
            let Some(item_url) = parse_lenient_url(raw) else {
                return false;
            };
            let (Some(p_host), Some(i_host)) = (page.host_str(), item_url.host_str()) else {
                return false;
            };
            base_domain(p_host) == base_domain(i_host)
        }
        UriMatchType::Never => false,
    }
}

fn parse_lenient_url(raw: &str) -> Option<Url> {
    if raw.contains("://") {
        Url::parse(raw).ok()
    } else {
        Url::parse(&format!("https://{raw}")).ok()
    }
}

fn host_and_port(url: &Url) -> Option<(String, Option<u16>)> {
    let host = url.host_str()?.to_ascii_lowercase();
    Some((host, url.port_or_known_default()))
}

fn base_domain(host: &str) -> String {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.parse::<std::net::IpAddr>().is_ok() {
        return lower;
    }
    let parts: Vec<&str> = lower.split('.').collect();
    if parts.len() <= 2 {
        return lower;
    }
    let last2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    let is_two_part_tld = matches!(
        last2.as_str(),
        "co.jp"
            | "ne.jp"
            | "or.jp"
            | "ac.jp"
            | "go.jp"
            | "co.uk"
            | "org.uk"
            | "com.au"
            | "com.br"
            | "co.kr"
            | "com.cn"
            | "com.tw"
    );
    let take = if is_two_part_tld && parts.len() >= 3 {
        3
    } else {
        2
    };
    parts[parts.len() - take..].join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_domain_matches_subdomains_and_japanese_tlds() {
        let gh = LoginUri {
            uri: "https://github.com/login".into(),
            match_type: UriMatchType::BaseDomain,
        };
        assert!(uri_matches("https://gist.github.com/auth", &gh));
        assert!(!uri_matches("https://gitlab.com/login", &gh));

        let jp = LoginUri {
            uri: "https://login.example.co.jp/".into(),
            match_type: UriMatchType::BaseDomain,
        };
        assert!(uri_matches("https://app.example.co.jp/home", &jp));
        assert!(!uri_matches("https://other.co.jp/", &jp));
    }

    #[test]
    fn host_exact_and_never_rules() {
        let host = LoginUri {
            uri: "https://vault.example.com:8443".into(),
            match_type: UriMatchType::Host,
        };
        assert!(uri_matches("https://vault.example.com:8443/#/login", &host));
        assert!(!uri_matches("https://vault.example.com/#/login", &host));

        let never = LoginUri {
            uri: "https://example.com".into(),
            match_type: UriMatchType::Never,
        };
        assert!(!uri_matches("https://example.com", &never));
    }
}
