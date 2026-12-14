//! User-configurable browser settings, search engine presets, validation, and Cotomet persistence.

mod codec;
mod presets;
mod validation;

pub use presets::*;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("Search URL must contain '%s' as the query placeholder")]
    MissingQueryPlaceholder,
    #[error("URL cannot be empty")]
    EmptyUrl,
}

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


#[cfg(test)]
mod tests {
    use std::fs;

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
