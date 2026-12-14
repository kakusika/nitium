//! Cotomet (`.ctmt`) serialization, parsing, and atomic file persistence for [`Settings`].

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cotomet::{Member, Scalar, Scope, Value};

use crate::Settings;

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
}
