//! Brave `adblock-rust` integration for network-level ad and tracker blocking.
//!
//! Ships a lightweight built-in baseline filter list and also loads any `.txt` EasyList /
//! EasyPrivacy / uBlock filter files placed under `<cwd>/.cache/adblock/`.
//! Set `NITIUM_ADBLOCK=0` to disable blocking at runtime.

use std::path::Path;

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;

/// Lightweight baseline EasyList-compatible rules for common ad networks, trackers,
/// and YouTube ad endpoints. Users can drop full EasyList / EasyPrivacy `.txt` files
/// into `.cache/adblock/` for broader coverage.
const BASELINE_RULES: &str = r#"
! Common ad networks & trackers
||doubleclick.net^
||googlesyndication.com^
||googleadservices.com^
||adservice.google.com^
||adservice.google.co.jp^
||pagead2.googlesyndication.com^
||tpc.googlesyndication.com^
||google-analytics.com^
||googletagmanager.com^
||googletagservices.com^
||adnxs.com^
||adsrvr.org^
||amazon-adsystem.com^
||criteo.com^
||criteo.net^
||outbrain.com^
||taboola.com^
||pubmatic.com^
||rubiconproject.com^
||openx.net^
||casalemedia.com^
||scorecardresearch.com^
||quantserve.com^
||hotjar.com^
||mixpanel.com^
||segment.io^
||ads.twitter.com^
||analytics.twitter.com^
||ads.linkedin.com^
||pixel.facebook.com^
||connect.facebook.net/signals/
||ad.doubleclick.net^
||static.ads-twitter.com^
||imasdk.googleapis.com^
||fundingchoicesmessages.google.com^

! YouTube ad & telemetry endpoints
||youtube.com/api/stats/ads^
||youtube.com/api/stats/qoe?*adformat=
||youtube.com/pagead/
||youtube.com/ptracking
||youtube.com/get_midroll_info
||m.youtube.com/api/stats/ads^
||m.youtube.com/pagead/
||www.youtube.com/api/stats/ads^
||www.youtube.com/pagead/
||googlevideo.com/videoplayback*&ctier=L&*&oad=
"#;

pub(crate) struct AdBlocker {
    enabled: bool,
    engine: Engine,
    blocked_count: u64,
}

impl AdBlocker {
    pub fn new() -> Self {
        let enabled = !std::env::var("NITIUM_ADBLOCK")
            .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
            .unwrap_or(false);

        if !enabled {
            return Self {
                enabled: false,
                engine: Engine::default(),
                blocked_count: 0,
            };
        }

        let mut filter_set = FilterSet::new(false);
        let opts = ParseOptions::default();
        filter_set.add_filter_list(BASELINE_RULES.to_string(), opts);

        let mut extra_files = 0usize;
        if let Ok(cwd) = std::env::current_dir() {
            let dir = cwd.join(".cache").join("adblock");
            extra_files = load_filter_dir(&dir, &mut filter_set);
        }

        let engine = Engine::new_with_filter_set(filter_set);
        if extra_files > 0 {
            eprintln!(
                "nitium-webview-cef: Brave adblock enabled (baseline + {extra_files} custom list(s))"
            );
        }

        Self {
            enabled: true,
            engine,
            blocked_count: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    #[cfg(test)]
    pub fn blocked_count(&self) -> u64 {
        self.blocked_count
    }

    /// Returns `true` if the network request should be blocked.
    pub fn should_block(
        &mut self,
        url: &str,
        source_url: &str,
        cdp_resource_type: &str,
        method: &str,
    ) -> bool {
        if !self.enabled {
            return false;
        }
        // Never block top-level document navigations to avoid breaking user-initiated loads.
        if cdp_resource_type.eq_ignore_ascii_case("Document") {
            return false;
        }

        let rtype = map_cdp_resource_type(cdp_resource_type);
        let source = if source_url.is_empty() {
            url
        } else {
            source_url
        };

        let Ok(request) = Request::new(url, source, rtype, method) else {
            return false;
        };
        let result = self.engine.check_network_request(&request);
        if result.should_block() {
            self.blocked_count += 1;
            true
        } else {
            false
        }
    }
}

fn load_filter_dir(dir: &Path, filter_set: &mut FilterSet) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut loaded = 0;
    let opts = ParseOptions::default();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("txt")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            filter_set.add_filter_list(text, opts);
            loaded += 1;
        }
    }
    loaded
}

fn map_cdp_resource_type(cdp: &str) -> &'static str {
    match cdp {
        "Stylesheet" => "stylesheet",
        "Image" => "image",
        "Media" => "media",
        "Font" => "font",
        "Script" => "script",
        "XHR" => "xhr",
        "Fetch" => "fetch",
        "SubDocument" => "subdocument",
        "Ping" => "ping",
        "WebSocket" => "websocket",
        _ => "other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_known_ad_and_tracker_urls() {
        let mut filter_set = FilterSet::new(false);
        filter_set.add_filter_list(BASELINE_RULES.to_string(), ParseOptions::default());
        let mut blocker = AdBlocker {
            enabled: true,
            engine: Engine::new_with_filter_set(filter_set),
            blocked_count: 0,
        };

        assert!(blocker.should_block(
            "https://pagead2.googlesyndication.com/pagead/js/adsbygoogle.js",
            "https://example.com/",
            "Script",
            "GET"
        ));
        assert!(blocker.should_block(
            "https://www.youtube.com/api/stats/ads?foo=1",
            "https://www.youtube.com/watch?v=abc",
            "XHR",
            "GET"
        ));
        assert_eq!(blocker.blocked_count(), 2);
    }

    #[test]
    fn allows_regular_content_and_top_level_documents() {
        let mut filter_set = FilterSet::new(false);
        filter_set.add_filter_list(BASELINE_RULES.to_string(), ParseOptions::default());
        let mut blocker = AdBlocker {
            enabled: true,
            engine: Engine::new_with_filter_set(filter_set),
            blocked_count: 0,
        };

        assert!(!blocker.should_block(
            "https://www.youtube.com/watch?v=abc",
            "https://www.youtube.com/",
            "Document",
            "GET"
        ));
        assert!(!blocker.should_block(
            "https://i.ytimg.com/vi/abc/hqdefault.jpg",
            "https://www.youtube.com/",
            "Image",
            "GET"
        ));
        assert_eq!(blocker.blocked_count(), 0);
    }
}
