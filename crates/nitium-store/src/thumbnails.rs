//! Rebuildable SQLite WAL cache (`thumbnails.db`) for page OGP metadata and resized
//! thumbnail images used by the Raindrop-style bookmarks grid view.

use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::ImageFormat;
use rusqlite::{Connection, OptionalExtension, params};
use url::Url;

use nitium_core::input::without_fragment;
use nitium_core::unix_now;

use crate::profile::Profile;

const SCHEMA_VERSION: i32 = 1;
const MAX_CACHED_PREVIEWS: i64 = 1000;
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_HTML_BYTES: u64 = 256 * 1024;
const MAX_IMAGE_BYTES: u64 = 8 * 1024 * 1024;
const THUMB_MAX_W: u32 = 480;
const THUMB_MAX_H: u32 = 300;

/// Cached OGP description + decoded thumbnail bytes (JPEG/PNG) for a bookmarked URL.
#[derive(Debug, Clone)]
pub struct CachedPreview {
    pub og_title: String,
    pub og_description: String,
    pub thumb_bytes: Option<Vec<u8>>,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub status: i32,
}

#[derive(Debug, Clone, Default)]
pub struct FetchedPreview {
    pub og_title: String,
    pub og_description: String,
    pub og_image_url: String,
    pub thumb_bytes: Option<Vec<u8>>,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub status: i32,
}

#[derive(Clone, Default)]
pub struct ThumbnailCache {
    conn: Option<Arc<Mutex<Connection>>>,
}

impl ThumbnailCache {
    pub fn open(profile: &Profile) -> Self {
        let path = profile.thumbnails_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match open_db(&path) {
            Ok(conn) => Self {
                conn: Some(Arc::new(Mutex::new(conn))),
            },
            Err(err) => {
                eprintln!(
                    "nitium-store: cannot open thumbnail cache {}: {err}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    pub fn get(&self, url: &str) -> Option<CachedPreview> {
        let conn = self.conn.as_ref()?;
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let key = without_fragment(url);
        guard
            .query_row(
                "SELECT og_title, og_description, thumb_blob, thumb_width, thumb_height, status
                 FROM page_previews WHERE url = ?1",
                params![key],
                |row| {
                    Ok(CachedPreview {
                        og_title: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        og_description: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        thumb_bytes: row.get::<_, Option<Vec<u8>>>(2)?,
                        thumb_width: row.get::<_, i64>(3)?.max(0) as u32,
                        thumb_height: row.get::<_, i64>(4)?.max(0) as u32,
                        status: row.get::<_, i32>(5)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn put(&self, url: &str, preview: &FetchedPreview) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let key = without_fragment(url);
        let now = unix_now() as i64;
        let _ = guard.execute(
            "INSERT INTO page_previews
             (url, og_title, og_description, og_image_url, thumb_blob, thumb_width, thumb_height, fetched_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(url) DO UPDATE SET
               og_title = excluded.og_title,
               og_description = excluded.og_description,
               og_image_url = excluded.og_image_url,
               thumb_blob = excluded.thumb_blob,
               thumb_width = excluded.thumb_width,
               thumb_height = excluded.thumb_height,
               fetched_at = excluded.fetched_at,
               status = excluded.status",
            params![
                key,
                preview.og_title,
                preview.og_description,
                preview.og_image_url,
                preview.thumb_bytes.as_deref(),
                i64::from(preview.thumb_width),
                i64::from(preview.thumb_height),
                now,
                preview.status,
            ],
        );
        // Keep cache bounded by LRU (`fetched_at`).
        let _ = guard.execute(
            "DELETE FROM page_previews WHERE url IN (
                SELECT url FROM page_previews ORDER BY fetched_at DESC LIMIT -1 OFFSET ?1
            )",
            params![MAX_CACHED_PREVIEWS],
        );
    }

    pub fn remove(&self, url: &str) {
        let Some(conn) = self.conn.as_ref() else {
            return;
        };
        let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.execute(
            "DELETE FROM page_previews WHERE url = ?1",
            params![without_fragment(url)],
        );
    }
}

fn open_db(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS page_previews (
            url TEXT PRIMARY KEY,
            og_title TEXT,
            og_description TEXT,
            og_image_url TEXT,
            thumb_blob BLOB,
            thumb_width INTEGER NOT NULL DEFAULT 0,
            thumb_height INTEGER NOT NULL DEFAULT 0,
            fetched_at INTEGER NOT NULL,
            status INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_page_previews_fetched ON page_previews(fetched_at DESC);",
    )?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(conn)
}

/// Fetches OGP metadata and a resized thumbnail for `url` (blocking; call on a worker thread).
pub fn fetch_preview_blocking(url: &str) -> FetchedPreview {
    let Ok(base) = Url::parse(url) else {
        return FetchedPreview {
            status: 2,
            ..Default::default()
        };
    };
    if !matches!(base.scheme(), "http" | "https") {
        return FetchedPreview {
            status: 1,
            ..Default::default()
        };
    }

    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(FETCH_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .new_agent();

    // YouTube HTML places og:image past large inline scripts; fetch the deterministic
    // video thumbnail directly from i.ytimg.com instead.
    if let Some(video_id) = extract_youtube_video_id(&base) {
        let candidates = [
            format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg"),
            format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg"),
        ];
        for thumb_url in &candidates {
            if let Ok(mut img_resp) = agent
                .get(thumb_url)
                .header("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) Nitium/0.1")
                .call()
                && (200..300).contains(&img_resp.status().as_u16())
                && let Ok(bytes) = img_resp
                    .body_mut()
                    .with_config()
                    .limit(MAX_IMAGE_BYTES)
                    .read_to_vec()
                && let Some((jpg, w, h)) = encode_thumbnail(&bytes)
            {
                return FetchedPreview {
                    og_image_url: thumb_url.clone(),
                    thumb_bytes: Some(jpg),
                    thumb_width: w,
                    thumb_height: h,
                    status: 0,
                    ..Default::default()
                };
            }
        }
    }

    let mut resp = match agent
        .get(url)
        .header("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) Nitium/0.1")
        .header("Accept", "text/html,application/xhtml+xml,image/*;q=0.8")
        .call()
    {
        Ok(r) => r,
        Err(_) => {
            return FetchedPreview {
                status: 2,
                ..Default::default()
            };
        }
    };

    if !(200..300).contains(&resp.status().as_u16()) {
        return FetchedPreview {
            status: 2,
            ..Default::default()
        };
    }

    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Direct image URLs can be thumbnailed immediately.
    if ct.starts_with("image/") {
        if let Ok(bytes) = resp
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE_BYTES)
            .read_to_vec()
            && let Some((jpg, w, h)) = encode_thumbnail(&bytes)
        {
            return FetchedPreview {
                og_image_url: url.to_string(),
                thumb_bytes: Some(jpg),
                thumb_width: w,
                thumb_height: h,
                status: 0,
                ..Default::default()
            };
        }
        return FetchedPreview {
            status: 1,
            ..Default::default()
        };
    }

    let html_bytes = match resp
        .body_mut()
        .with_config()
        .limit(MAX_HTML_BYTES)
        .read_to_vec()
    {
        Ok(b) => b,
        Err(_) => {
            return FetchedPreview {
                status: 2,
                ..Default::default()
            };
        }
    };
    let html = String::from_utf8_lossy(&html_bytes);
    let (og_title, og_description, raw_img) = extract_ogp_meta(&html);

    let img_url = raw_img
        .as_deref()
        .and_then(|u| base.join(u).ok())
        .map(|u| u.to_string())
        .unwrap_or_default();

    let mut thumb_bytes = None;
    let mut thumb_width = 0;
    let mut thumb_height = 0;

    if !img_url.is_empty()
        && let Ok(mut img_resp) = agent
            .get(&img_url)
            .header("User-Agent", "Mozilla/5.0 (X11; Linux x86_64) Nitium/0.1")
            .call()
        && (200..300).contains(&img_resp.status().as_u16())
        && let Ok(bytes) = img_resp
            .body_mut()
            .with_config()
            .limit(MAX_IMAGE_BYTES)
            .read_to_vec()
        && let Some((jpg, w, h)) = encode_thumbnail(&bytes)
    {
        thumb_bytes = Some(jpg);
        thumb_width = w;
        thumb_height = h;
    }

    let status = if thumb_bytes.is_some() { 0 } else { 1 };
    FetchedPreview {
        og_title,
        og_description,
        og_image_url: img_url,
        thumb_bytes,
        thumb_width,
        thumb_height,
        status,
    }
}

/// Extracts a YouTube video ID from `youtube.com/watch?v=...`, `youtu.be/...`,
/// `youtube.com/shorts/...`, or `youtube.com/embed/...`.
pub fn extract_youtube_video_id(url: &Url) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let is_yt = host == "youtube.com"
        || host == "www.youtube.com"
        || host == "m.youtube.com"
        || host == "music.youtube.com";
    if is_yt {
        if url.path() == "/watch" {
            for (k, v) in url.query_pairs() {
                if k == "v" && is_valid_yt_id(&v) {
                    return Some(v.into_owned());
                }
            }
        }
        let mut segs = url.path_segments()?;
        let first = segs.next()?;
        if matches!(first, "shorts" | "embed" | "live" | "v")
            && let Some(id) = segs.next()
            && is_valid_yt_id(id)
        {
            return Some(id.to_string());
        }
    } else if host == "youtu.be" || host == "www.youtu.be" {
        let id = url.path_segments()?.next()?;
        if is_valid_yt_id(id) {
            return Some(id.to_string());
        }
    }
    None
}

fn is_valid_yt_id(s: &str) -> bool {
    (8..=16).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn encode_thumbnail(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = img.thumbnail(THUMB_MAX_W, THUMB_MAX_H);
    let rgb = resized.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(rgb)
        .write_to(&mut out, ImageFormat::Jpeg)
        .ok()?;
    Some((out.into_inner(), w, h))
}

/// Lightweight, allocation-minimal extractor for `og:title`, `og:description`, `description`,
/// `og:image`, and `twitter:image` from HTML `<meta ...>` tags.
pub fn extract_ogp_meta(html: &str) -> (String, String, Option<String>) {
    let mut og_title = String::new();
    let mut og_desc = String::new();
    let mut meta_desc = String::new();
    let mut og_image: Option<String> = None;
    let mut twitter_image: Option<String> = None;

    let lower = html.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<meta") {
        let start = pos + rel;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        pos = start + end_rel + 1;

        let key = extract_attr(tag, "property")
            .or_else(|| extract_attr(tag, "name"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(content) = extract_attr(tag, "content") else {
            continue;
        };
        let content = decode_basic_entities(content.trim());
        if content.is_empty() {
            continue;
        }
        match key.as_str() {
            "og:title" if og_title.is_empty() => og_title = content,
            "og:description" if og_desc.is_empty() => og_desc = content,
            "description" if meta_desc.is_empty() => meta_desc = content,
            "og:image" | "og:image:secure_url" if og_image.is_none() => og_image = Some(content),
            "twitter:image" | "twitter:image:src" if twitter_image.is_none() => {
                twitter_image = Some(content)
            }
            _ => {}
        }
    }

    let desc = if !og_desc.is_empty() {
        og_desc
    } else {
        meta_desc
    };
    (og_title, desc, og_image.or(twitter_image))
}

fn extract_attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{name}=");
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find(&needle) {
        let idx = search_from + rel;
        // Ensure attribute name boundary (preceded by whitespace).
        if idx > 0 && !tag.as_bytes()[idx - 1].is_ascii_whitespace() {
            search_from = idx + needle.len();
            continue;
        }
        let val_start = idx + needle.len();
        let rest = tag[val_start..].trim_start();
        if let Some(after_q) = rest.strip_prefix('"') {
            let end = after_q.find('"')?;
            return Some(after_q[..end].to_string());
        }
        if let Some(after_q) = rest.strip_prefix('\'') {
            let end = after_q.find('\'')?;
            return Some(after_q[..end].to_string());
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        return Some(rest[..end].to_string());
    }
    None
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_ogp_meta_regardless_of_attribute_order() {
        let html = r#"
            <html><head>
            <meta content="https://cdn.example.com/cover.png?w=1200&amp;q=80" property="og:image">
            <meta property="og:description" content="A fast Rust &amp; Slint browser">
            <meta property="og:title" content="Nitium">
            </head></html>
        "#;
        let (title, desc, img) = extract_ogp_meta(html);
        assert_eq!(title, "Nitium");
        assert_eq!(desc, "A fast Rust & Slint browser");
        assert_eq!(
            img.as_deref(),
            Some("https://cdn.example.com/cover.png?w=1200&q=80")
        );
    }

    #[test]
    fn extracts_youtube_video_ids() {
        let cases = [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s", Some("dQw4w9WgXcQ")),
            ("https://youtu.be/dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("https://www.youtube.com/shorts/dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("https://www.youtube.com/", None),
            ("https://example.com/watch?v=dQw4w9WgXcQ", None),
        ];
        for (raw, expected) in cases {
            let u = Url::parse(raw).unwrap();
            assert_eq!(extract_youtube_video_id(&u).as_deref(), expected, "{raw}");
        }
    }
}
