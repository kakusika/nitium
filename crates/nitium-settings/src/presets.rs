//! Built-in search engine and appearance preset tables.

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

/// Bookmarks view mode presets as `(id, display_name)`.
pub const BOOKMARKS_VIEW_MODE_PRESETS: &[(&str, &str)] = &[
    ("grid", "Grid"),
    ("masonry", "Masonry"),
    ("list", "List"),
];

/// Bookmarks card size presets as `(id, display_name)`.
pub const BOOKMARKS_CARD_SIZE_PRESETS: &[(&str, &str)] = &[
    ("small", "Small"),
    ("medium", "Medium"),
    ("large", "Large"),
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
