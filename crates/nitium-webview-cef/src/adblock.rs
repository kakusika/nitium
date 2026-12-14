//! Brave `adblock-rust` integration for network-level ad/tracker blocking and
//! cosmetic CSS hiding.
//!
//! - Ships a built-in baseline filter list for instant zero-latency blocking.
//! - Automatically downloads and caches EasyList, EasyPrivacy, uBlock filters, and
//!   Japanese filters under `<cache_dir>/adblock/` (e.g. `~/.cache/nitium/adblock/`)
//!   in a background thread (24h TTL) without blocking startup.
//! - Serializes the compiled engine to `<cache_dir>/adblock/engine.dat` so subsequent
//!   launches load 100k+ rules in a few milliseconds.
//! - Users can also drop any custom `.txt` filter list into `<cache_dir>/adblock/`.
//! - Set `NITIUM_ADBLOCK=0` to disable blocking, or `NITIUM_ADBLOCK_LOG=1` to log blocks.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use adblock::Engine;
use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;

const LIST_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(15);
const ENGINE_CACHE_FILE: &str = "engine.dat";
const MAX_COSMETIC_SELECTORS: usize = 2000;

const DEFAULT_FILTER_LISTS: &[(&str, &str)] = &[
    ("easylist.txt", "https://easylist.to/easylist/easylist.txt"),
    (
        "easyprivacy.txt",
        "https://easylist.to/easylist/easyprivacy.txt",
    ),
    (
        "ublock-filters.txt",
        "https://ublockorigin.github.io/uAssets/filters/filters.txt",
    ),
    (
        "japanese.txt",
        "https://filters.adtidy.org/extension/ublock/filters/7.txt",
    ),
];

/// Lightweight baseline EasyList-compatible rules for instant blocking before
/// the full lists finish downloading on a fresh cache.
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

! Common Japanese ad networks
||i-mobile.co.jp^
||microad.jp^
||microad.net^
||gssprt.jp^
||adingo.jp^
||fluct.jp^
||nend.net^
||zucks.net^
||ad-stir.com^
||popin.cc^
||logly.co.jp^
||genieesspv.jp^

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

/// Shared, hot-reloadable serialized `adblock::Engine` snapshot across the IO and UI threads.
pub(crate) struct AdblockManager {
    generation: AtomicU64,
    snapshot: RwLock<Vec<u8>>,
    log_blocks: bool,
}

impl AdblockManager {
    /// Loads cached `engine.dat` (or builds from local `.txt` + baseline) immediately,
    /// and spawns a background updater if any default filter list is missing or older than 24h.
    pub fn start(cache_dir: Option<PathBuf>) -> Arc<Self> {
        let log_blocks = std::env::var_os("NITIUM_ADBLOCK_LOG").is_some();

        let (initial_bytes, needs_download) = if let Some(dir) = cache_dir.as_ref() {
            let _ = fs::create_dir_all(dir);
            let bytes = load_or_build_serialized_engine(dir);
            let stale = any_default_list_stale(dir);
            (bytes, stale)
        } else {
            (build_engine_from_lists(&[]).serialize(), false)
        };

        let manager = Arc::new(Self {
            generation: AtomicU64::new(1),
            snapshot: RwLock::new(initial_bytes),
            log_blocks,
        });

        let offline = std::env::var("NITIUM_ADBLOCK_OFFLINE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if needs_download && !offline && let Some(dir) = cache_dir {
            let mgr = Arc::clone(&manager);
            let _ = std::thread::Builder::new()
                .name("nitium-adblock-update".into())
                .spawn(move || {
                    if download_stale_lists(&dir) {
                        let engine = build_engine_from_dir(&dir);
                        let bytes = engine.serialize();
                        write_atomic(&dir.join(ENGINE_CACHE_FILE), &bytes);
                        if let Ok(mut guard) = mgr.snapshot.write() {
                            *guard = bytes;
                            mgr.generation.fetch_add(1, Ordering::Release);
                        }
                        eprintln!(
                            "nitium-webview-cef: adblock filter lists updated and hot-reloaded"
                        );
                    }
                });
        }

        manager
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn clone_snapshot(&self) -> (u64, Vec<u8>) {
        let guard = self.snapshot.read().unwrap_or_else(|e| e.into_inner());
        let generation = self.generation.load(Ordering::Acquire);
        (generation, guard.clone())
    }
}

pub(crate) struct AdBlocker {
    manager: Option<Arc<AdblockManager>>,
    local_gen: u64,
    engine: Engine,
    blocked_count: u64,
    log_blocks: bool,
}

impl AdBlocker {
    pub fn from_manager(manager: Arc<AdblockManager>) -> Self {
        let log_blocks = manager.log_blocks;
        let mut blocker = Self {
            manager: Some(manager),
            local_gen: 0,
            engine: Engine::default(),
            blocked_count: 0,
            log_blocks,
        };
        blocker.sync_from_manager();
        blocker
    }

    fn sync_from_manager(&mut self) {
        let Some(mgr) = self.manager.as_ref() else {
            return;
        };
        let remote_gen = mgr.generation();
        if remote_gen == self.local_gen {
            return;
        }
        let (generation, bytes) = mgr.clone_snapshot();
        let mut engine = Engine::default();
        if engine.deserialize(&bytes).is_ok() {
            self.engine = engine;
            self.local_gen = generation;
        }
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
        self.sync_from_manager();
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
            if self.log_blocks {
                eprintln!("[adblock] BLOCK ({rtype}) {url}");
            }
            true
        } else {
            false
        }
    }

    /// Builds a CSS stylesheet hiding ad containers matched for `url` by cosmetic filters.
    pub fn cosmetic_css_for_url(&mut self, url: &str) -> Option<String> {
        self.sync_from_manager();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return None;
        }
        let resources = self.engine.url_cosmetic_resources(url);
        if resources.hide_selectors.is_empty() {
            return None;
        }
        let mut css = String::new();
        let mut count = 0usize;
        for sel in resources.hide_selectors.iter().take(MAX_COSMETIC_SELECTORS) {
            let s = sel.trim();
            if s.is_empty() {
                continue;
            }
            if count > 0 {
                css.push(',');
            }
            css.push_str(s);
            count += 1;
        }
        if count == 0 {
            return None;
        }
        css.push_str("{display:none!important}");
        if self.log_blocks {
            eprintln!("[adblock] COSMETIC ({count} selectors) {url}");
        }
        Some(css)
    }
}

fn load_or_build_serialized_engine(dir: &Path) -> Vec<u8> {
    let dat_path = dir.join(ENGINE_CACHE_FILE);
    if is_engine_cache_fresh(dir, &dat_path)
        && let Ok(bytes) = fs::read(&dat_path)
    {
        let mut probe = Engine::default();
        if probe.deserialize(&bytes).is_ok() {
            return bytes;
        }
    }
    let engine = build_engine_from_dir(dir);
    let bytes = engine.serialize();
    write_atomic(&dat_path, &bytes);
    bytes
}

fn is_engine_cache_fresh(dir: &Path, dat_path: &Path) -> bool {
    let Ok(dat_mtime) = fs::metadata(dat_path).and_then(|m| m.modified()) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return true;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("txt")
            && let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified())
            && mtime > dat_mtime
        {
            return false;
        }
    }
    true
}

fn any_default_list_stale(dir: &Path) -> bool {
    let now = SystemTime::now();
    for (filename, _) in DEFAULT_FILTER_LISTS {
        let path = dir.join(filename);
        let Ok(mtime) = fs::metadata(&path).and_then(|m| m.modified()) else {
            return true;
        };
        let age = now.duration_since(mtime).unwrap_or(LIST_TTL);
        if age >= LIST_TTL {
            return true;
        }
    }
    false
}

fn download_stale_lists(dir: &Path) -> bool {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .build()
        .new_agent();
    let now = SystemTime::now();
    let mut updated_any = false;

    for (filename, url) in DEFAULT_FILTER_LISTS {
        let path = dir.join(filename);
        let fresh = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age < LIST_TTL);
        if fresh {
            continue;
        }
        match agent.get(*url).call() {
            Ok(mut resp) => match resp.body_mut().read_to_string() {
                Ok(text) if text.len() > 256 => {
                    write_atomic(&path, text.as_bytes());
                    updated_any = true;
                }
                _ => {}
            },
            Err(err) => {
                eprintln!("nitium-webview-cef: failed to fetch adblock list {filename}: {err}");
            }
        }
    }
    updated_any
}

fn build_engine_from_dir(dir: &Path) -> Engine {
    let mut lists = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("txt"))
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(text) = fs::read_to_string(&path) {
                lists.push(text);
            }
        }
    }
    build_engine_from_lists(&lists)
}

fn build_engine_from_lists(extra_lists: &[String]) -> Engine {
    let mut filter_set = FilterSet::new(false);
    let opts = ParseOptions::default();
    filter_set.add_filter_list(BASELINE_RULES.to_string(), opts);
    for text in extra_lists {
        filter_set.add_filter_list(text.clone(), opts);
    }
    Engine::new_with_filter_set(filter_set)
}

fn write_atomic(path: &Path, data: &[u8]) {
    let tmp = path.with_extension("tmp");
    if fs::write(&tmp, data).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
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

    fn test_blocker_with_rules(rules: &str) -> AdBlocker {
        let mut filter_set = FilterSet::new(false);
        filter_set.add_filter_list(rules.to_string(), ParseOptions::default());
        AdBlocker {
            manager: None,
            local_gen: 1,
            engine: Engine::new_with_filter_set(filter_set),
            blocked_count: 0,
            log_blocks: false,
        }
    }

    #[test]
    fn blocks_known_ad_and_tracker_urls() {
        let mut blocker = test_blocker_with_rules(BASELINE_RULES);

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
        assert!(blocker.should_block(
            "https://spdeliver.i-mobile.co.jp/script/ad.js",
            "https://news.example.jp/",
            "SubDocument",
            "GET"
        ));
        assert_eq!(blocker.blocked_count(), 3);
    }

    #[test]
    fn allows_regular_content_and_top_level_documents() {
        let mut blocker = test_blocker_with_rules(BASELINE_RULES);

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

    #[test]
    fn generates_cosmetic_css_for_matching_domain() {
        let mut blocker = test_blocker_with_rules("example.com##.ad-banner\nexample.com###promo\n");
        let css = blocker
            .cosmetic_css_for_url("https://example.com/article")
            .expect("cosmetic CSS");
        assert!(css.contains(".ad-banner"));
        assert!(css.contains("#promo"));
        assert!(css.ends_with("{display:none!important}"));
        assert!(blocker.cosmetic_css_for_url("https://other.test/").is_none());
    }

    #[test]
    fn ignores_unsupported_ubo_replace_rules_without_overblocking() {
        let mut blocker = test_blocker_with_rules(
            r#"||www.youtube.com/youtubei/v1/player?$xhr,1p,replace=/"adPlacements"/"no_ads"/"#,
        );
        assert!(!blocker.should_block(
            "https://www.youtube.com/youtubei/v1/player?prettyPrint=false",
            "https://www.youtube.com/watch?v=abc",
            "XHR",
            "POST"
        ));
    }
}
