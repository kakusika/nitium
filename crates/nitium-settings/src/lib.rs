//! User settings (`settings.ctmt`) and search presets for the Nitium browser.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cotomet::{Member, Scalar, Scope, Value};
use thiserror::Error;

const FILE_HEADER: &str = "::kind(nitium.settings, version: \"0.1.0\")";

/// Search engine preset containing a display name and a query template containing `%s`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchPreset {
    pub name: &'static str,
    pub url_template: &'static str,
}

/// Known search engines as `(name, URL template)`; `%s` is replaced with the query.
pub const SEARCH_PRESETS: &[SearchPreset] = &[
    SearchPreset {
        name: "Google",
        url_template: "https://www.google.com/search?q=%s",
    },
    SearchPreset {
        name: "DuckDuckGo",
        url_template: "https://duckduckgo.com/?q=%s",
    },
    SearchPreset {
        name: "Bing",
        url_template: "https://www.bing.com/search?q=%s",
    },
    SearchPreset {
        name: "Brave",
        url_template: "https://search.brave.com/search?q=%s",
    },
    SearchPreset {
        name: "Yahoo",
        url_template: "https://search.yahoo.com/search?p=%s",
    },
    SearchPreset {
        name: "Ecosia",
        url_template: "https://www.ecosia.org/search?q=%s",
    },
];

pub const DEFAULT_HOME_URL: &str = "https://servo.org";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SettingsError {
    #[error("Search URL must contain '%s' as the query placeholder")]
    MissingQueryPlaceholder,
    #[error("URL cannot be empty")]
    EmptyUrl,
    #[error("Invalid URL format: {0}")]
    InvalidUrl(String),
}

/// Color schemes as `(id, display_name)`.
pub const THEME_SCHEMES: &[(&str, &str)] = &[
    ("system", "System"),
    ("origiri", "Origiri"),
    ("fluent", "Fluent"),
    ("blender", "Blender"),
    ("tokyonight", "TokyoNight"),
    ("catppuccin", "Catppuccin"),
    ("flexoki", "Flexoki"),
];

/// Corner radius presets as `(id, display_name)`.
pub const CORNER_RADIUS_PRESETS: &[(&str, &str)] = &[
    ("disabled", "None (0px)"),
    ("small", "Small (4px)"),
    ("medium", "Medium (8px)"),
    ("large", "Large (14px)"),
    ("circle", "Circle"),
];

/// Border width presets as `(id, display_name)`.
pub const BORDER_WIDTH_PRESETS: &[(&str, &str)] = &[
    ("disabled", "None (0px)"),
    ("thin", "Thin (0.5px)"),
    ("default", "Default (1px)"),
    ("thick", "Thick (2px)"),
];

/// UI scale presets as `(id, display_name)`.
pub const UI_SCALE_PRESETS: &[(&str, &str)] = &[
    ("0.8", "0.8x"),
    ("1.0", "1.0x"),
    ("1.2", "1.2x"),
    ("1.5", "1.5x"),
];

/// Animation speed presets as `(id, display_name)`.
pub const ANIMATION_SPEED_PRESETS: &[(&str, &str)] = &[
    ("none", "None (0ms)"),
    ("fast", "Fast"),
    ("normal", "Normal"),
    ("slow", "Slow"),
];

/// Tab bar layout presets as `(id, display_name)`.
pub const TAB_BAR_LAYOUT_PRESETS: &[(&str, &str)] = &[
    ("horizontal", "Horizontal"),
    ("vertical", "Vertical"),
];

/// Accent color presets as `(value, display_name)`.
pub const ACCENT_COLOR_PRESETS: &[(&str, &str)] = &[
    ("system", "System"),
    ("default", "Default"),
    ("#d43838", "Umeboshi"),
    ("#d12a55", "Crimson"),
    ("#3b82f6", "Blue"),
    ("#10b981", "Emerald"),
    ("#8b5cf6", "Purple"),
    ("#f97316", "Orange"),
];

/// Persistent user configuration for Nitium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Page opened at startup when there is nothing to restore.
    pub home_url: String,
    /// Search URL template containing `%s`.
    pub search_url: String,
    /// Reopen the tabs of the previous session at startup.
    pub restore_session: bool,
    /// Theme color scheme (`"system"`, `"origiri"`, `"fluent"`, `"blender"`,
    /// `"tokyonight"`, `"catppuccin"`, `"flexoki"`).
    pub theme_scheme: String,
    /// Theme variant (`"dark"`, `"light"`, or `"origiri-rice-card"` when
    /// `theme_scheme == "origiri"`).
    pub theme_variant: String,
    /// Accent color preference (`"system"`, `"default"`, or `#rrggbb` hex).
    pub accent_color: String,
    /// Corner radius preset (`"disabled"`, `"small"`, `"medium"`, `"large"`, `"circle"`).
    pub corner_radius: String,
    /// Border width preset (`"disabled"`, `"thin"`, `"default"`, `"thick"`).
    pub border_width: String,
    /// UI scale preset (`"0.8"`, `"1.0"`, `"1.2"`, `"1.5"`).
    pub ui_scale: String,
    /// Animation speed preset (`"none"`, `"fast"`, `"normal"`, `"slow"`).
    pub animation_speed: String,
    /// Tab bar layout preset (`"horizontal"`, `"vertical"`).
    pub tab_bar_layout: String,
    /// Let Firefox DevTools connect to inspect pages; each connection still asks first.
    /// Read when the web engine starts.
    pub remote_debugging: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            home_url: DEFAULT_HOME_URL.to_string(),
            search_url: SEARCH_PRESETS[0].url_template.to_string(),
            restore_session: true,
            theme_scheme: "origiri".to_string(),
            theme_variant: "dark".to_string(),
            accent_color: "default".to_string(),
            corner_radius: "small".to_string(),
            border_width: "default".to_string(),
            ui_scale: "1.0".to_string(),
            animation_speed: "normal".to_string(),
            tab_bar_layout: "horizontal".to_string(),
            remote_debugging: false,
        }
    }
}

fn is_in_presets(presets: &[(&str, &str)], value: &str) -> bool {
    presets.iter().any(|(id, _)| *id == value)
}

fn is_valid_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

fn text_value(value: &str) -> Value {
    Value::Scalar(Scalar::Text(value.to_string()))
}

fn bool_value(value: bool) -> Value {
    Value::Scalar(Scalar::Bool(value))
}

fn assign_str(slot: &mut String, value: Option<&Value>) {
    if let Some(s) = value.and_then(Value::as_str) {
        *slot = s.to_string();
    }
}

fn assign_bool(slot: &mut bool, value: Option<&Value>) {
    if let Some(b) = value.and_then(Value::as_bool) {
        *slot = b;
    }
}

fn lookup_nested<'a>(root: &'a Scope, section: &str, key: &str) -> Option<&'a Value> {
    if let Some(scope) = root.get_scope(section) {
        return scope.get_value(key);
    }
    root.get_value(section)
        .and_then(Value::as_tuple)
        .and_then(|tuple| tuple.get_value(key))
}

fn sibling_tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

impl Settings {
    /// Loads settings from a file path, returning defaults if the file does not exist or is invalid.
    pub fn load_from_path(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(doc) = cotomet::parse_document(&content) else {
            return Self::default();
        };
        Self::from_scope(&doc.body)
    }

    /// Saves settings atomically to the given file path, preserving comments and formatting
    /// on untouched entries when an existing valid `.ctmt` file is present.
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let scope = self.to_scope();
        let rendered = if let Ok(existing) = fs::read_to_string(path)
            && let Ok(mut doc) = cotomet::edit::Document::parse(&existing)
            && doc.apply_scope(&scope).is_ok()
        {
            let mut text = doc.as_str().to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text
        } else {
            format!("{FILE_HEADER}\n\n{}\n", cotomet::print_scope(&scope))
        };

        // Write to a sibling temporary file and rename for atomicity.
        let tmp_path = sibling_tmp_path(path);
        fs::write(&tmp_path, rendered.as_bytes())?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    fn from_scope(body: &Scope) -> Self {
        let mut settings = Self::default();
        assign_str(&mut settings.home_url, body.get_value("home_url"));
        assign_str(&mut settings.search_url, body.get_value("search_url"));
        assign_bool(&mut settings.restore_session, body.get_value("restore_session"));

        assign_str(&mut settings.theme_scheme, lookup_nested(body, "theme", "scheme"));
        assign_str(&mut settings.theme_variant, lookup_nested(body, "theme", "variant"));
        assign_str(&mut settings.accent_color, lookup_nested(body, "theme", "accent_color"));
        assign_str(&mut settings.corner_radius, lookup_nested(body, "theme", "corner_radius"));
        assign_str(&mut settings.border_width, lookup_nested(body, "theme", "border_width"));
        assign_str(&mut settings.ui_scale, lookup_nested(body, "theme", "ui_scale"));
        assign_str(
            &mut settings.animation_speed,
            lookup_nested(body, "theme", "animation_speed"),
        );

        assign_str(
            &mut settings.tab_bar_layout,
            lookup_nested(body, "layout", "tab_bar"),
        );

        assign_bool(
            &mut settings.remote_debugging,
            lookup_nested(body, "developer", "remote_debugging"),
        );

        settings.sanitized()
    }

    fn to_scope(&self) -> Scope {
        let theme = Scope::from_entries([
            ("scheme".to_string(), Member::Value(text_value(&self.theme_scheme))),
            ("variant".to_string(), Member::Value(text_value(&self.theme_variant))),
            (
                "accent_color".to_string(),
                Member::Value(text_value(&self.accent_color)),
            ),
            (
                "corner_radius".to_string(),
                Member::Value(text_value(&self.corner_radius)),
            ),
            (
                "border_width".to_string(),
                Member::Value(text_value(&self.border_width)),
            ),
            ("ui_scale".to_string(), Member::Value(text_value(&self.ui_scale))),
            (
                "animation_speed".to_string(),
                Member::Value(text_value(&self.animation_speed)),
            ),
        ]);
        let layout = Scope::from_entries([(
            "tab_bar".to_string(),
            Member::Value(text_value(&self.tab_bar_layout)),
        )]);
        let developer = Scope::from_entries([(
            "remote_debugging".to_string(),
            Member::Value(bool_value(self.remote_debugging)),
        )]);

        Scope::from_entries([
            ("home_url".to_string(), Member::Value(text_value(&self.home_url))),
            (
                "search_url".to_string(),
                Member::Value(text_value(&self.search_url)),
            ),
            (
                "restore_session".to_string(),
                Member::Value(bool_value(self.restore_session)),
            ),
            ("theme".to_string(), Member::Scope(theme)),
            ("layout".to_string(), Member::Scope(layout)),
            ("developer".to_string(), Member::Scope(developer)),
        ])
    }

    /// Resets all appearance fields to their default values while keeping
    /// non-appearance preferences (home URL, search engine, session, debugging).
    pub fn reset_appearance(&mut self) {
        let defaults = Self::default();
        self.theme_scheme = defaults.theme_scheme;
        self.theme_variant = defaults.theme_variant;
        self.accent_color = defaults.accent_color;
        self.corner_radius = defaults.corner_radius;
        self.border_width = defaults.border_width;
        self.ui_scale = defaults.ui_scale;
        self.animation_speed = defaults.animation_speed;
    }

    /// Sanitizes values that cannot work (e.g. search URL without `%s` or invalid theme tokens).
    pub fn sanitized(mut self) -> Self {
        let defaults = Settings::default();
        if !self.search_url.contains("%s") {
            self.search_url = defaults.search_url;
        }
        if self.home_url.trim().is_empty() {
            self.home_url = defaults.home_url;
        }
        if !is_in_presets(THEME_SCHEMES, &self.theme_scheme) {
            self.theme_scheme = defaults.theme_scheme;
        }
        let variant_valid = match self.theme_variant.as_str() {
            "dark" | "light" => true,
            "origiri-rice-card" => self.theme_scheme == "origiri",
            _ => false,
        };
        if !variant_valid {
            self.theme_variant = defaults.theme_variant;
        }
        let accent = self.accent_color.trim();
        if accent == "system" || accent == "default" || is_valid_hex_color(accent) {
            if accent.len() != self.accent_color.len() {
                self.accent_color = accent.to_string();
            }
        } else {
            self.accent_color = defaults.accent_color;
        }
        if !is_in_presets(CORNER_RADIUS_PRESETS, &self.corner_radius) {
            self.corner_radius = defaults.corner_radius;
        }
        if !is_in_presets(BORDER_WIDTH_PRESETS, &self.border_width) {
            self.border_width = defaults.border_width;
        }
        if !is_in_presets(UI_SCALE_PRESETS, &self.ui_scale) {
            self.ui_scale = defaults.ui_scale;
        }
        if !is_in_presets(ANIMATION_SPEED_PRESETS, &self.animation_speed) {
            self.animation_speed = defaults.animation_speed;
        }
        if !is_in_presets(TAB_BAR_LAYOUT_PRESETS, &self.tab_bar_layout) {
            self.tab_bar_layout = defaults.tab_bar_layout;
        }
        self
    }

    /// Finds matching preset index (if `search_url` corresponds to a known preset).
    pub fn search_preset_index(&self) -> Option<usize> {
        SEARCH_PRESETS
            .iter()
            .position(|preset| preset.url_template == self.search_url)
    }

    /// Sets the search URL from a preset index.
    pub fn set_search_preset(&mut self, index: usize) -> bool {
        if let Some(preset) = SEARCH_PRESETS.get(index) {
            self.search_url = preset.url_template.to_string();
            true
        } else {
            false
        }
    }

    /// Validates a candidate search URL template.
    pub fn validate_search_url(template: &str) -> Result<(), SettingsError> {
        let trimmed = template.trim();
        if trimmed.is_empty() {
            return Err(SettingsError::EmptyUrl);
        }
        if !trimmed.contains("%s") {
            return Err(SettingsError::MissingQueryPlaceholder);
        }
        Ok(())
    }

    /// Validates a candidate home URL.
    pub fn validate_home_url(url: &str) -> Result<(), SettingsError> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err(SettingsError::EmptyUrl);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_usable() {
        let settings = Settings::default();
        assert!(settings.search_url.contains("%s"));
        assert!(settings.restore_session);
        assert_eq!(settings.theme_scheme, "origiri");
        assert_eq!(settings.theme_variant, "dark");
        assert_eq!(settings.accent_color, "default");
        assert_eq!(settings.corner_radius, "small");
        assert_eq!(settings.border_width, "default");
        assert_eq!(settings.ui_scale, "1.0");
        assert_eq!(settings.animation_speed, "normal");
        assert_eq!(settings.tab_bar_layout, "horizontal");
        assert!(!settings.remote_debugging, "DevTools stay closed unless asked for");
        assert!(SEARCH_PRESETS.iter().all(|preset| preset.url_template.contains("%s")));
        assert!(THEME_SCHEMES.iter().any(|(id, _)| *id == "system"));
        assert!(THEME_SCHEMES.iter().any(|(id, _)| *id == "origiri"));
        assert!(THEME_SCHEMES.iter().any(|(id, _)| *id == "catppuccin"));
        assert!(CORNER_RADIUS_PRESETS.iter().any(|(id, _)| *id == "circle"));
        assert!(BORDER_WIDTH_PRESETS.iter().any(|(id, _)| *id == "thin"));
        assert!(UI_SCALE_PRESETS.iter().any(|(id, _)| *id == "1.2"));
        assert!(ANIMATION_SPEED_PRESETS.iter().any(|(id, _)| *id == "none"));
        assert!(TAB_BAR_LAYOUT_PRESETS.iter().any(|(id, _)| *id == "vertical"));
        assert!(ACCENT_COLOR_PRESETS.iter().any(|(id, _)| *id == "system"));
    }

    #[test]
    fn presets_matching() {
        let mut settings = Settings::default();
        assert_eq!(settings.search_preset_index(), Some(0)); // Google

        assert!(settings.set_search_preset(1)); // DuckDuckGo
        assert_eq!(settings.search_url, SEARCH_PRESETS[1].url_template);
        assert_eq!(settings.search_preset_index(), Some(1));

        settings.search_url = "https://custom.search/?q=%s".into();
        assert_eq!(settings.search_preset_index(), None);
    }

    #[test]
    fn validation() {
        assert!(Settings::validate_search_url("https://example.com/?q=%s").is_ok());
        assert_eq!(
            Settings::validate_search_url("https://example.com/?q=test"),
            Err(SettingsError::MissingQueryPlaceholder)
        );
        assert_eq!(Settings::validate_search_url(""), Err(SettingsError::EmptyUrl));

        assert!(Settings::validate_home_url("https://servo.org").is_ok());
        assert_eq!(Settings::validate_home_url(""), Err(SettingsError::EmptyUrl));
    }

    #[test]
    fn round_trip_persistence() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitium-test-settings-roundtrip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let path = temp_dir.join("settings.ctmt");

        let settings = Settings {
            home_url: "https://example.com".into(),
            search_url: "https://duckduckgo.com/?q=%s".into(),
            restore_session: false,
            theme_scheme: "catppuccin".into(),
            theme_variant: "light".into(),
            accent_color: "#d12a55".into(),
            corner_radius: "large".into(),
            border_width: "thin".into(),
            ui_scale: "1.2".into(),
            animation_speed: "fast".into(),
            tab_bar_layout: "vertical".into(),
            remote_debugging: true,
        };

        settings.save_to_path(&path).expect("save");
        let loaded = Settings::load_from_path(&path);
        assert_eq!(loaded, settings);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn fresh_save_writes_header_and_scope_blocks() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitium-test-settings-format-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let path = temp_dir.join("settings.ctmt");

        let settings = Settings::default();
        settings.save_to_path(&path).expect("save");

        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.starts_with("::kind(nitium.settings, version: \"0.1.0\")\n\n"), "{raw}");
        assert!(raw.contains("theme {\n"), "{raw}");
        assert!(raw.contains("layout {\n"), "{raw}");
        assert!(raw.contains("developer {\n"), "{raw}");
        assert_eq!(Settings::load_from_path(&path), settings);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn save_preserves_comments_and_header() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitium-test-settings-comments-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).expect("mkdir");
        let path = temp_dir.join("settings.ctmt");

        let hand_edited = r##"::kind(nitium.settings, version: "0.1.0")

// General startup settings
home_url: "https://example.org" // keep this comment
search_url: "https://duckduckgo.com/?q=%s"
restore_session: true

// Appearance preferences
theme {
  scheme: origiri
  variant: dark
  accent_color: default
  corner_radius: small
  border_width: default
  ui_scale: "1.0"
  animation_speed: normal
}

developer {
  remote_debugging: false
}
"##;
        fs::write(&path, hand_edited).expect("write");

        let mut settings = Settings::load_from_path(&path);
        assert_eq!(settings.home_url, "https://example.org");
        settings.theme_scheme = "catppuccin".into();
        settings.save_to_path(&path).expect("save");

        let updated = fs::read_to_string(&path).expect("read");
        assert!(updated.contains("::kind(nitium.settings, version: \"0.1.0\")"), "{updated}");
        assert!(updated.contains("// General startup settings"), "{updated}");
        assert!(updated.contains("// keep this comment"), "{updated}");
        assert!(updated.contains("// Appearance preferences"), "{updated}");
        assert!(updated.contains("scheme: catppuccin"), "{updated}");
        assert_eq!(Settings::load_from_path(&path), settings);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn dotted_keys_and_partial_files_load_cleanly() {
        let temp_dir =
            std::env::temp_dir().join(format!("nitium-test-settings-dotted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).expect("mkdir");
        let path = temp_dir.join("settings.ctmt");

        fs::write(
            &path,
            "theme.scheme: tokyonight\nlayout.tab_bar: vertical\ndeveloper.remote_debugging: true\n",
        )
        .expect("write");

        let loaded = Settings::load_from_path(&path);
        assert_eq!(loaded.theme_scheme, "tokyonight");
        assert_eq!(loaded.tab_bar_layout, "vertical");
        assert!(loaded.remote_debugging);
        assert_eq!(loaded.home_url, Settings::default().home_url);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn reset_appearance_preserves_general_settings() {
        let mut settings = Settings {
            home_url: "https://example.com".into(),
            search_url: "https://duckduckgo.com/?q=%s".into(),
            restore_session: false,
            theme_scheme: "blender".into(),
            theme_variant: "light".into(),
            accent_color: "#3b82f6".into(),
            corner_radius: "disabled".into(),
            border_width: "thick".into(),
            ui_scale: "1.5".into(),
            animation_speed: "none".into(),
            tab_bar_layout: "vertical".into(),
            remote_debugging: true,
        };

        settings.reset_appearance();

        let defaults = Settings::default();
        assert_eq!(settings.home_url, "https://example.com");
        assert_eq!(settings.search_url, "https://duckduckgo.com/?q=%s");
        assert!(!settings.restore_session);
        assert_eq!(settings.tab_bar_layout, "vertical");
        assert!(settings.remote_debugging);
        assert_eq!(settings.theme_scheme, defaults.theme_scheme);
        assert_eq!(settings.theme_variant, defaults.theme_variant);
        assert_eq!(settings.accent_color, defaults.accent_color);
        assert_eq!(settings.corner_radius, defaults.corner_radius);
        assert_eq!(settings.border_width, defaults.border_width);
        assert_eq!(settings.ui_scale, defaults.ui_scale);
        assert_eq!(settings.animation_speed, defaults.animation_speed);
    }

    #[test]
    fn sanitization_repairs_invalid_values() {
        let broken = Settings {
            home_url: "".into(),
            search_url: "https://broken.com".into(),
            restore_session: true,
            theme_scheme: "unknown-scheme".into(),
            theme_variant: "invalid".into(),
            accent_color: "not-a-color".into(),
            corner_radius: "   ".into(),
            border_width: "huge".into(),
            ui_scale: "3.0".into(),
            animation_speed: "instant".into(),
            tab_bar_layout: "diagonal".into(),
            remote_debugging: false,
        };
        let sanitized = broken.sanitized();
        assert_eq!(sanitized, Settings::default());

        // `origiri-rice-card` is only valid on `origiri` scheme.
        let rice_on_fluent = Settings {
            theme_scheme: "fluent".into(),
            theme_variant: "origiri-rice-card".into(),
            ..Settings::default()
        }
        .sanitized();
        assert_eq!(rice_on_fluent.theme_scheme, "fluent");
        assert_eq!(rice_on_fluent.theme_variant, "dark");

        // `origiri-rice-card` is preserved on `origiri` scheme.
        let rice_on_origiri = Settings {
            theme_scheme: "origiri".into(),
            theme_variant: "origiri-rice-card".into(),
            accent_color: "  #d43838  ".into(),
            ..Settings::default()
        }
        .sanitized();
        assert_eq!(rice_on_origiri.theme_variant, "origiri-rice-card");
        assert_eq!(rice_on_origiri.accent_color, "#d43838");
    }
}
