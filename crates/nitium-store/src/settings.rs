//! Cotomet (`.ctmt`) persistence for [`nitium_settings::Settings`] (`settings.ctmt`).

use std::fs;
use std::io;
use std::path::Path;

use cotomet::{Member, Scalar, Scope, Value};
use nitium_settings::Settings;

use crate::profile::Profile;
use crate::storage;

const FILE_HEADER: &str = "::kind(nitium.settings, version: \"0.1.0\")";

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

fn from_scope(body: &Scope) -> Settings {
    let mut settings = Settings::default();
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
        &mut settings.bookmark_bar_visible,
        lookup_nested(body, "layout", "bookmark_bar"),
    );
    assign_str(
        &mut settings.bookmark_bar_source,
        lookup_nested(body, "layout", "bookmark_bar_source"),
    );

    assign_str(
        &mut settings.bookmarks_view_mode,
        lookup_nested(body, "bookmarks", "view_mode"),
    );
    assign_str(
        &mut settings.bookmarks_card_size,
        lookup_nested(body, "bookmarks", "card_size"),
    );
    assign_bool(
        &mut settings.bookmarks_show_thumbnails,
        lookup_nested(body, "bookmarks", "show_thumbnails"),
    );

    assign_str(
        &mut settings.download_dir,
        lookup_nested(body, "downloads", "dir"),
    );

    assign_bool(
        &mut settings.remote_debugging,
        lookup_nested(body, "developer", "remote_debugging"),
    );

    settings.sanitized()
}

fn to_scope(settings: &Settings) -> Scope {
    let theme = Scope::from_entries([
        ("scheme".to_string(), Member::Value(text_value(&settings.theme_scheme))),
        ("variant".to_string(), Member::Value(text_value(&settings.theme_variant))),
        (
            "accent_color".to_string(),
            Member::Value(text_value(&settings.accent_color)),
        ),
        (
            "corner_radius".to_string(),
            Member::Value(text_value(&settings.corner_radius)),
        ),
        (
            "border_width".to_string(),
            Member::Value(text_value(&settings.border_width)),
        ),
        ("ui_scale".to_string(), Member::Value(text_value(&settings.ui_scale))),
        (
            "animation_speed".to_string(),
            Member::Value(text_value(&settings.animation_speed)),
        ),
    ]);
    let layout = Scope::from_entries([
        (
            "tab_bar".to_string(),
            Member::Value(text_value(&settings.tab_bar_layout)),
        ),
        (
            "bookmark_bar".to_string(),
            Member::Value(bool_value(settings.bookmark_bar_visible)),
        ),
        (
            "bookmark_bar_source".to_string(),
            Member::Value(text_value(&settings.bookmark_bar_source)),
        ),
    ]);
    let bookmarks = Scope::from_entries([
        (
            "view_mode".to_string(),
            Member::Value(text_value(&settings.bookmarks_view_mode)),
        ),
        (
            "card_size".to_string(),
            Member::Value(text_value(&settings.bookmarks_card_size)),
        ),
        (
            "show_thumbnails".to_string(),
            Member::Value(bool_value(settings.bookmarks_show_thumbnails)),
        ),
    ]);
    let downloads = Scope::from_entries([(
        "dir".to_string(),
        Member::Value(text_value(&settings.download_dir)),
    )]);
    let developer = Scope::from_entries([(
        "remote_debugging".to_string(),
        Member::Value(bool_value(settings.remote_debugging)),
    )]);

    Scope::from_entries([
        ("home_url".to_string(), Member::Value(text_value(&settings.home_url))),
        (
            "search_url".to_string(),
            Member::Value(text_value(&settings.search_url)),
        ),
        (
            "restore_session".to_string(),
            Member::Value(bool_value(settings.restore_session)),
        ),
        ("theme".to_string(), Member::Scope(theme)),
        ("layout".to_string(), Member::Scope(layout)),
        ("bookmarks".to_string(), Member::Scope(bookmarks)),
        ("downloads".to_string(), Member::Scope(downloads)),
        ("developer".to_string(), Member::Scope(developer)),
    ])
}

/// Persistence extension methods for [`nitium_settings::Settings`].
pub trait SettingsExt: Sized {
    /// Loads settings from `<profile>/settings.ctmt`, falling back to defaults if absent or invalid.
    fn load(profile: &Profile) -> Self;
    /// Atomically saves settings to `<profile>/settings.ctmt`, preserving comments on untouched keys.
    fn save(&self, profile: &Profile) -> io::Result<()>;
    /// Loads settings from an arbitrary `.ctmt` path.
    fn load_from_path(path: &Path) -> Self;
    /// Atomically saves settings to an arbitrary `.ctmt` path.
    fn save_to_path(&self, path: &Path) -> io::Result<()>;
}

impl SettingsExt for Settings {
    fn load(profile: &Profile) -> Self {
        Self::load_from_path(&profile.settings_path())
    }

    fn save(&self, profile: &Profile) -> io::Result<()> {
        self.save_to_path(&profile.settings_path())
    }

    fn load_from_path(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(doc) = cotomet::parse_document(&content) else {
            return Self::default();
        };
        from_scope(&doc.body)
    }

    fn save_to_path(&self, path: &Path) -> io::Result<()> {
        let scope = to_scope(self);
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

        storage::save_text(path, &rendered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn first_run_uses_defaults() {
        let profile = Profile::from_dir(scratch_dir("settings-first-run"));
        assert_eq!(Settings::load(&profile), Settings::default());
    }

    #[test]
    fn round_trip_persistence() {
        let profile = Profile::from_dir(scratch_dir("settings-roundtrip"));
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
            bookmark_bar_visible: false,
            bookmark_bar_source: "workspace:current".into(),
            bookmarks_view_mode: "masonry".into(),
            bookmarks_card_size: "small".into(),
            bookmarks_show_thumbnails: false,
            download_dir: "/tmp/nitium-downloads".into(),
            remote_debugging: true,
        };
        settings.save(&profile).expect("save");
        assert_eq!(Settings::load(&profile), settings);
    }

    #[test]
    fn fresh_save_writes_header_and_scope_blocks() {
        let path = scratch_dir("settings-format").join("settings.ctmt");
        let settings = Settings::default();
        settings.save_to_path(&path).expect("save");

        let raw = fs::read_to_string(&path).expect("read");
        assert!(raw.starts_with("::kind(nitium.settings, version: \"0.1.0\")\n\n"), "{raw}");
        assert!(raw.contains("theme {\n"), "{raw}");
        assert!(raw.contains("layout {\n"), "{raw}");
        assert!(raw.contains("developer {\n"), "{raw}");
        assert_eq!(Settings::load_from_path(&path), settings);
    }

    #[test]
    fn save_preserves_comments_and_header() {
        let path = scratch_dir("settings-comments").join("settings.ctmt");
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
    }

    #[test]
    fn dotted_keys_and_partial_files_load_cleanly() {
        let path = scratch_dir("settings-dotted").join("settings.ctmt");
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
    }
}
