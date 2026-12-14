//! Sanitization, preset matching, and input validation for [`Settings`].

use crate::presets::{
    ANIMATION_SPEED_PRESETS, BOOKMARKS_CARD_SIZE_PRESETS, BOOKMARKS_VIEW_MODE_PRESETS,
    BORDER_WIDTH_PRESETS, CORNER_RADIUS_PRESETS, SEARCH_PRESETS, TAB_BAR_LAYOUT_PRESETS,
    THEME_SCHEMES, UI_SCALE_PRESETS,
};
use crate::{Settings, SettingsError};

fn is_in_presets(presets: &[(&str, &str)], value: &str) -> bool {
    presets.iter().any(|(id, _)| *id == value)
}

fn is_valid_hex_color(value: &str) -> bool {
    value.len() == 7
        && value.starts_with('#')
        && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}


impl Settings {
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
        if !is_in_presets(BOOKMARKS_VIEW_MODE_PRESETS, &self.bookmarks_view_mode) {
            self.bookmarks_view_mode = defaults.bookmarks_view_mode;
        }
        if !is_in_presets(BOOKMARKS_CARD_SIZE_PRESETS, &self.bookmarks_card_size) {
            self.bookmarks_card_size = defaults.bookmarks_card_size;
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

