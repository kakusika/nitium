//! Native Slint image viewer controller for [`BrowserApp`].
//!
//! Handles local (`file://`) and web (`http(s)://`) images with background decoding,
//! EXIF metadata extraction and orientation correction, rotation/flip, background toggle,
//! eyedropper color picking, clipboard copy, save-as, and local directory navigation.

use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use image::{ImageFormat, RgbaImage};
use slint::{Color, Global, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use url::Url;

use crate::ExifEntry;

use super::BrowserApp;

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"];
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Returns `true` if `url` looks like a direct image URL (local or web).
pub(super) fn is_image_url(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "file" | "http" | "https") {
        return false;
    }
    if let Some(ext) = Path::new(parsed.path())
        .extension()
        .and_then(|e| e.to_str())
    {
        let lower = ext.to_ascii_lowercase();
        if IMAGE_EXTENSIONS.contains(&lower.as_str()) {
            return true;
        }
    }
    // Support CDN URLs like `https://pbs.twimg.com/media/xxx?format=jpg`.
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("format") || k.eq_ignore_ascii_case("fm") {
            let lower = v.to_ascii_lowercase();
            if IMAGE_EXTENSIONS.contains(&lower.as_str()) {
                return true;
            }
        }
    }
    false
}

#[derive(Default)]
pub(super) struct ImageViewerState {
    generation: u64,
    current_url: String,
    file_name: String,
    raw_bytes: Vec<u8>,
    base_image: Option<RgbaImage>,
    display_image: Option<RgbaImage>,
    rotation_quarters: u8,
    flip_h: bool,
    flip_v: bool,
    siblings: Vec<PathBuf>,
    sibling_index: usize,
    bypass_urls: HashSet<String>,
}

struct LoadedImage {
    file_name: String,
    format_label: String,
    raw_bytes: Vec<u8>,
    base_image: RgbaImage,
    exif: Vec<(String, String)>,
    siblings: Vec<PathBuf>,
    sibling_index: usize,
}

enum LoadOutcome {
    Image(LoadedImage),
    /// Remote URL returned non-image Content-Type (e.g. HTML page ending in `.png`).
    NotAnImage(String),
    Error(String),
}

impl BrowserApp {
    pub(super) fn init_image_viewer_ui(&self) {
        if let Some(ui) = self.image_viewer_ui() {
            ui.set_checker_tile(build_checker_tile());
        }
    }

    pub(super) fn should_open_in_image_viewer(&self, url: &str) -> bool {
        if !is_image_url(url) {
            return false;
        }
        let guard = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
        !guard.bypass_urls.contains(url)
    }

    pub(super) fn open_image_viewer(&self, url: &str) {
        let Some(ui) = self.image_viewer_ui() else {
            return;
        };
        if let Some(browser) = self.browser() {
            browser.set_active_page("image".into());
        }

        let generation = {
            let mut st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
            if st.current_url == url && st.display_image.is_some() {
                // Already loaded for this URL.
                return;
            }
            st.generation += 1;
            st.current_url = url.to_string();
            st.raw_bytes.clear();
            st.base_image = None;
            st.display_image = None;
            st.rotation_quarters = 0;
            st.flip_h = false;
            st.flip_v = false;
            st.siblings.clear();
            st.sibling_index = 0;
            st.generation
        };

        ui.set_loading(true);
        ui.set_error_message(SharedString::default());
        ui.set_notice_message(SharedString::default());
        ui.set_fit_mode(true);
        ui.set_zoom(1.0);
        ui.set_pan_x(0.0);
        ui.set_pan_y(0.0);
        ui.set_picked_valid(false);
        ui.set_exif_entries(ModelRc::from(Rc::new(VecModel::<ExifEntry>::default())));
        ui.set_has_siblings(false);
        ui.set_sibling_label(SharedString::default());

        let state = Arc::clone(&self.image_viewer);
        let weak_ui = ui.as_weak();
        let weak_browser = self.browser().map(|b| b.as_weak());
        let url_owned = url.to_string();

        std::thread::spawn(move || {
            let outcome = load_image_blocking(&url_owned);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_ui.upgrade() else {
                    return;
                };
                match outcome {
                    LoadOutcome::Image(loaded) => {
                        let width = loaded.base_image.width();
                        let height = loaded.base_image.height();
                        let size_label = format_byte_size(loaded.raw_bytes.len());
                        let slint_img = rgba_to_slint_image(&loaded.base_image);
                        let exif_rows: Vec<ExifEntry> = loaded
                            .exif
                            .into_iter()
                            .map(|(label, value)| ExifEntry {
                                label: label.into(),
                                value: value.into(),
                            })
                            .collect();
                        let has_siblings = loaded.siblings.len() > 1;
                        let sibling_label = if has_siblings {
                            format!("{} / {}", loaded.sibling_index + 1, loaded.siblings.len())
                        } else {
                            String::new()
                        };

                        {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.generation != generation {
                                return;
                            }
                            st.file_name = loaded.file_name.clone();
                            st.raw_bytes = loaded.raw_bytes;
                            st.display_image = Some(loaded.base_image.clone());
                            st.base_image = Some(loaded.base_image);
                            st.siblings = loaded.siblings;
                            st.sibling_index = loaded.sibling_index;
                        }

                        ui.set_loading(false);
                        ui.set_image(slint_img);
                        ui.set_image_width(width as i32);
                        ui.set_image_height(height as i32);
                        ui.set_file_name(loaded.file_name.into());
                        ui.set_format_label(loaded.format_label.into());
                        ui.set_dimensions_label(format!("{width} × {height}").into());
                        ui.set_file_size_label(size_label.into());
                        ui.set_exif_entries(ModelRc::from(Rc::new(VecModel::from(exif_rows))));
                        ui.set_has_siblings(has_siblings);
                        ui.set_sibling_label(sibling_label.into());
                    }
                    LoadOutcome::NotAnImage(non_img_url) => {
                        {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.generation != generation {
                                return;
                            }
                            st.bypass_urls.insert(non_img_url);
                        }
                        ui.set_loading(false);
                        if let Some(browser) = weak_browser.and_then(|w| w.upgrade()) {
                            browser.set_active_page(SharedString::default());
                        }
                    }
                    LoadOutcome::Error(msg) => {
                        {
                            let st = state.lock().unwrap_or_else(|e| e.into_inner());
                            if st.generation != generation {
                                return;
                            }
                        }
                        ui.set_loading(false);
                        ui.set_error_message(msg.into());
                    }
                }
            });
        });
    }

    pub(super) fn image_viewer_rotate(&self, delta_quarters: i8) {
        let mut st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
        st.rotation_quarters = ((st.rotation_quarters as i8 + delta_quarters).rem_euclid(4)) as u8;
        self.apply_image_transform_locked(&mut st);
    }

    pub(super) fn image_viewer_flip(&self, horizontal: bool) {
        let mut st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
        if horizontal {
            st.flip_h = !st.flip_h;
        } else {
            st.flip_v = !st.flip_v;
        }
        self.apply_image_transform_locked(&mut st);
    }

    fn apply_image_transform_locked(&self, st: &mut ImageViewerState) {
        let Some(base) = st.base_image.as_ref() else {
            return;
        };
        let mut img = match st.rotation_quarters % 4 {
            1 => image::imageops::rotate90(base),
            2 => image::imageops::rotate180(base),
            3 => image::imageops::rotate270(base),
            _ => base.clone(),
        };
        if st.flip_h {
            image::imageops::flip_horizontal_in_place(&mut img);
        }
        if st.flip_v {
            image::imageops::flip_vertical_in_place(&mut img);
        }
        let (w, h) = img.dimensions();
        let slint_img = rgba_to_slint_image(&img);
        st.display_image = Some(img);

        if let Some(ui) = self.image_viewer_ui() {
            ui.set_image(slint_img);
            ui.set_image_width(w as i32);
            ui.set_image_height(h as i32);
            ui.set_dimensions_label(format!("{w} × {h}").into());
        }
    }

    pub(super) fn image_viewer_cycle_bg(&self) {
        let Some(ui) = self.image_viewer_ui() else {
            return;
        };
        let next = match ui.get_bg_mode().as_str() {
            "checker" => "dark",
            "dark" => "light",
            _ => "checker",
        };
        ui.set_bg_mode(next.into());
    }

    pub(super) fn image_viewer_toggle_eyedropper(&self) {
        let Some(ui) = self.image_viewer_ui() else {
            return;
        };
        let next = !ui.get_eyedropper_active();
        ui.set_eyedropper_active(next);
        if !next {
            ui.set_picked_valid(false);
        }
    }

    pub(super) fn image_viewer_hover_pixel(&self, norm_x: f32, norm_y: f32) {
        let Some(ui) = self.image_viewer_ui() else {
            return;
        };
        if !ui.get_eyedropper_active() {
            return;
        }
        let sampled = self.sample_display_pixel(norm_x, norm_y);
        if let Some((r, g, b, _a)) = sampled {
            ui.set_picked_valid(true);
            ui.set_picked_color(Color::from_argb_u8(255, r, g, b));
            ui.set_picked_hex(format!("#{r:02X}{g:02X}{b:02X}").into());
            ui.set_picked_rgb(format!("rgb({r}, {g}, {b})").into());
        } else {
            ui.set_picked_valid(false);
        }
    }

    pub(super) fn image_viewer_pick_pixel(&self, norm_x: f32, norm_y: f32) {
        let Some((r, g, b, _a)) = self.sample_display_pixel(norm_x, norm_y) else {
            return;
        };
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        self.host.copy_text(&hex);
        if let Some(ui) = self.image_viewer_ui() {
            ui.set_picked_valid(true);
            ui.set_picked_color(Color::from_argb_u8(255, r, g, b));
            ui.set_picked_hex(hex.clone().into());
            ui.set_picked_rgb(format!("rgb({r}, {g}, {b})").into());
            ui.set_notice_message(format!("Copied {hex}").into());
        }
    }

    fn sample_display_pixel(&self, norm_x: f32, norm_y: f32) -> Option<(u8, u8, u8, u8)> {
        if !(0.0..=1.0).contains(&norm_x) || !(0.0..=1.0).contains(&norm_y) {
            return None;
        }
        let st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
        let img = st.display_image.as_ref()?;
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            return None;
        }
        let px = ((norm_x * w as f32).floor() as u32).min(w - 1);
        let py = ((norm_y * h as f32).floor() as u32).min(h - 1);
        let p = img.get_pixel(px, py);
        Some((p[0], p[1], p[2], p[3]))
    }

    pub(super) fn image_viewer_toggle_exif(&self) {
        if let Some(ui) = self.image_viewer_ui() {
            ui.set_exif_open(!ui.get_exif_open());
        }
    }

    pub(super) fn image_viewer_copy_image(&self) {
        let data = {
            let st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
            st.display_image
                .as_ref()
                .map(|img| (img.width(), img.height(), img.as_raw().clone()))
        };
        if let Some((w, h, bytes)) = data {
            self.host.copy_image(w, h, &bytes);
            if let Some(ui) = self.image_viewer_ui() {
                ui.set_notice_message("Image copied to clipboard".into());
            }
        }
    }

    pub(super) fn image_viewer_save_image(&self) {
        let (suggested, payload) = {
            let st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
            let transformed = st.rotation_quarters != 0 || st.flip_h || st.flip_v;
            let bytes = if !transformed && !st.raw_bytes.is_empty() {
                Some(st.raw_bytes.clone())
            } else if let Some(img) = st.display_image.as_ref() {
                let mut buf = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(img.clone())
                    .write_to(&mut buf, ImageFormat::Png)
                    .ok()
                    .map(|()| buf.into_inner())
            } else {
                None
            };
            let name = if st.file_name.is_empty() {
                "image.png".to_string()
            } else if transformed {
                let stem = Path::new(&st.file_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image");
                format!("{stem}.png")
            } else {
                st.file_name.clone()
            };
            (name, bytes)
        };

        let Some(bytes) = payload else {
            return;
        };
        let weak_ui = self.image_viewer_ui().map(|u| u.as_weak());
        self.host.save_file(
            &suggested,
            Box::new(move |dest| {
                let Some(path) = dest else {
                    return;
                };
                let res = std::fs::write(&path, &bytes);
                if let Some(ui) = weak_ui.and_then(|w| w.upgrade()) {
                    match res {
                        Ok(()) => {
                            let fname = path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("file");
                            ui.set_notice_message(format!("Saved {fname}").into());
                        }
                        Err(err) => {
                            ui.set_error_message(format!("Save failed: {err}").into());
                        }
                    }
                }
            }),
        );
    }

    pub(super) fn image_viewer_step_sibling(&self, delta: isize) {
        let next_url = {
            let st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
            if st.siblings.len() <= 1 {
                return;
            }
            let len = st.siblings.len() as isize;
            let next_idx = (st.sibling_index as isize + delta).rem_euclid(len) as usize;
            Url::from_file_path(&st.siblings[next_idx])
                .ok()
                .map(|u| u.to_string())
        };
        if let Some(url) = next_url {
            self.navigate(&url);
        }
    }

    pub(super) fn image_viewer_open_in_webview(&self) {
        let url = {
            let mut st = self.image_viewer.lock().unwrap_or_else(|e| e.into_inner());
            if st.current_url.is_empty() {
                return;
            }
            let url = st.current_url.clone();
            st.bypass_urls.insert(url.clone());
            url
        };
        if let Some(browser) = self.browser() {
            browser.set_active_page(SharedString::default());
        }
        self.navigate(&url);
    }
}

fn load_image_blocking(url: &str) -> LoadOutcome {
    let Ok(parsed) = Url::parse(url) else {
        return LoadOutcome::Error("Invalid URL".into());
    };

    let (raw_bytes, file_name, siblings, sibling_index) = match parsed.scheme() {
        "file" => {
            let Ok(path) = parsed.to_file_path() else {
                return LoadOutcome::Error("Invalid file path".into());
            };
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(err) => return LoadOutcome::Error(format!("Cannot read file: {err}")),
            };
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
                .to_string();
            let (siblings, idx) = scan_sibling_images(&path);
            (bytes, name, siblings, idx)
        }
        "http" | "https" => {
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(HTTP_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .new_agent();
            let mut resp = match agent.get(url).call() {
                Ok(r) => r,
                Err(err) => return LoadOutcome::Error(format!("Network error: {err}")),
            };
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return LoadOutcome::NotAnImage(url.to_string());
            }
            if let Some(ct) = resp.headers().get("content-type").and_then(|v| v.to_str().ok()) {
                let ct_lower = ct.to_ascii_lowercase();
                if !ct_lower.starts_with("image/") && !ct_lower.starts_with("application/octet-stream") {
                    return LoadOutcome::NotAnImage(url.to_string());
                }
            }
            let bytes = match resp
                .body_mut()
                .with_config()
                .limit(MAX_IMAGE_BYTES as u64)
                .read_to_vec()
            {
                Ok(b) => b,
                Err(err) => return LoadOutcome::Error(format!("Failed to read image: {err}")),
            };
            let name = Path::new(parsed.path())
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("image")
                .to_string();
            (bytes, name, Vec::new(), 0)
        }
        _ => return LoadOutcome::NotAnImage(url.to_string()),
    };

    let format_label = image::guess_format(&raw_bytes)
        .map(format_name)
        .unwrap_or("Image")
        .to_string();

    let (exif_entries, orientation) = extract_exif(&raw_bytes);

    let decoded = match image::load_from_memory(&raw_bytes) {
        Ok(img) => apply_exif_orientation(img.to_rgba8(), orientation),
        Err(err) => {
            if parsed.scheme() != "file" {
                return LoadOutcome::NotAnImage(url.to_string());
            }
            return LoadOutcome::Error(format!("Unsupported or corrupt image: {err}"));
        }
    };

    LoadOutcome::Image(LoadedImage {
        file_name,
        format_label,
        raw_bytes,
        base_image: decoded,
        exif: exif_entries,
        siblings,
        sibling_index,
    })
}

fn scan_sibling_images(path: &Path) -> (Vec<PathBuf>, usize) {
    let Some(parent) = path.parent() else {
        return (Vec::new(), 0);
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return (Vec::new(), 0);
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
        an.cmp(&bn)
    });
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let idx = files
        .iter()
        .position(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == canon)
        .unwrap_or(0);
    (files, idx)
}

fn extract_exif(bytes: &[u8]) -> (Vec<(String, String)>, u32) {
    let Ok(exif_data) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) else {
        return (Vec::new(), 1);
    };

    let orientation = exif_data
        .get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .unwrap_or(1);

    const WANTED: &[(exif::Tag, &str)] = &[
        (exif::Tag::Make, "Camera Make"),
        (exif::Tag::Model, "Camera Model"),
        (exif::Tag::LensModel, "Lens"),
        (exif::Tag::DateTimeOriginal, "Date Taken"),
        (exif::Tag::ExposureTime, "Exposure"),
        (exif::Tag::FNumber, "Aperture"),
        (exif::Tag::PhotographicSensitivity, "ISO"),
        (exif::Tag::FocalLength, "Focal Length"),
        (exif::Tag::ColorSpace, "Color Space"),
        (exif::Tag::Software, "Software"),
        (exif::Tag::Artist, "Artist"),
        (exif::Tag::Copyright, "Copyright"),
        (exif::Tag::ImageDescription, "Description"),
    ];

    let mut entries = Vec::new();
    for (tag, label) in WANTED {
        if let Some(field) = exif_data.get_field(*tag, exif::In::PRIMARY) {
            let val = field.display_value().with_unit(&exif_data).to_string();
            let clean = val.trim().trim_matches('"').trim();
            if !clean.is_empty() {
                entries.push(((*label).to_string(), clean.to_string()));
            }
        }
    }
    (entries, orientation)
}

fn apply_exif_orientation(img: RgbaImage, orientation: u32) -> RgbaImage {
    match orientation {
        2 => image::imageops::flip_horizontal(&img),
        3 => image::imageops::rotate180(&img),
        4 => image::imageops::flip_vertical(&img),
        5 => image::imageops::flip_horizontal(&image::imageops::rotate90(&img)),
        6 => image::imageops::rotate90(&img),
        7 => image::imageops::flip_horizontal(&image::imageops::rotate270(&img)),
        8 => image::imageops::rotate270(&img),
        _ => img,
    }
}

fn rgba_to_slint_image(img: &RgbaImage) -> Image {
    let (w, h) = img.dimensions();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Image::from_rgba8(buf)
}

fn build_checker_tile() -> Image {
    const TILE: u32 = 16;
    const HALF: u32 = TILE / 2;
    let mut pixels = vec![0u8; (TILE * TILE * 4) as usize];
    for y in 0..TILE {
        for x in 0..TILE {
            let light = ((x / HALF) + (y / HALF)) % 2 == 0;
            let c = if light { 0x3a } else { 0x28 };
            let i = ((y * TILE + x) * 4) as usize;
            pixels[i] = c;
            pixels[i + 1] = c;
            pixels[i + 2] = c;
            pixels[i + 3] = 0xff;
        }
    }
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&pixels, TILE, TILE);
    Image::from_rgba8(buf)
}

fn format_name(fmt: ImageFormat) -> &'static str {
    match fmt {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::WebP => "WebP",
        ImageFormat::Gif => "GIF",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Ico => "ICO",
        _ => "Image",
    }
}

fn format_byte_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_local_and_web_image_urls() {
        assert!(is_image_url("file:///home/user/photo.PNG"));
        assert!(is_image_url("https://example.com/a/b/pic.webp?w=800"));
        assert!(is_image_url("https://pbs.twimg.com/media/abc?format=jpg&name=large"));
        assert!(!is_image_url("https://example.com/index.html"));
        assert!(!is_image_url("nitium://notes"));
    }

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(format_byte_size(512), "512 B");
        assert_eq!(format_byte_size(2048), "2.0 KB");
        assert_eq!(format_byte_size(2 * 1024 * 1024), "2.00 MB");
    }
}
