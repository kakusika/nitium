//! Glue between `origiri-theme`'s resolved tokens and Slint's `Tokens` global.

use std::sync::RwLock;

use origiri_theme::palette::{self, PalettePreset, RgbColor};
use origiri_theme::{
    AnimationSpeed, BorderWidth, CornerRadius, ResolvedTheme, Rgba, ThemeSettings,
};
use slint::Color;

use nitium_settings::Settings;

use crate::Tokens;

/// A theme color as a Slint color.
pub fn color(rgba: Rgba) -> Color {
    Color::from_argb_u8(rgba.a, rgba.r, rgba.g, rgba.b)
}

/// Whether the OS exposes a full color palette that `"system"` scheme can use.
pub fn system_scheme_available() -> bool {
    cached_os_theme().full_palette.is_some()
}

pub fn corner_radius_from_str(s: &str) -> CornerRadius {
    match s {
        "disabled" => CornerRadius::Disabled,
        "small" => CornerRadius::Small,
        "medium" => CornerRadius::Medium,
        "large" => CornerRadius::Large,
        "circle" => CornerRadius::Circle,
        _ => CornerRadius::Small,
    }
}

pub fn border_width_from_str(s: &str) -> BorderWidth {
    match s {
        "disabled" => BorderWidth::Disabled,
        "thin" => BorderWidth::Thin,
        "default" => BorderWidth::Default,
        "thick" => BorderWidth::Thick,
        _ => BorderWidth::Default,
    }
}

pub fn ui_scale_from_str(s: &str) -> f32 {
    match s.trim().parse::<f32>() {
        Ok(v) if v.is_finite() && v > 0.0 => v,
        _ => 1.0,
    }
}

pub fn animation_speed_from_str(s: &str) -> (AnimationSpeed, bool) {
    match s {
        "none" => (AnimationSpeed::Normal, false),
        "fast" => (AnimationSpeed::Fast, true),
        "normal" => (AnimationSpeed::Normal, true),
        "slow" => (AnimationSpeed::Slow, true),
        _ => (AnimationSpeed::Normal, true),
    }
}

/// Resolves the `origiri-theme` variant id from scheme, variant, and OS dark mode.
pub fn resolve_variant_id(scheme: &str, variant: &str, system_dark: bool) -> &'static str {
    match scheme {
        "system" => {
            if system_dark {
                "dark"
            } else {
                "light"
            }
        }
        "origiri" => match variant {
            "origiri-rice-card" => "origiri-rice-card",
            "light" => "light",
            _ => "dark",
        },
        "fluent" => {
            if variant == "light" {
                "fluent-light"
            } else {
                "fluent-dark"
            }
        }
        "blender" => {
            if variant == "light" {
                "blender-light"
            } else {
                "blender-dark"
            }
        }
        "tokyonight" => {
            if variant == "light" {
                "tokyonight-day"
            } else {
                "tokyonight-night"
            }
        }
        "catppuccin" => {
            if variant == "light" {
                "catppuccin-latte"
            } else {
                "catppuccin-mocha"
            }
        }
        "flexoki" => {
            if variant == "light" {
                "flexoki-light"
            } else {
                "flexoki-dark"
            }
        }
        _ => {
            if variant == "light" {
                "light"
            } else {
                "dark"
            }
        }
    }
}

#[derive(Clone, Copy)]
struct OsSnapshot {
    is_dark: bool,
    accent: Option<RgbColor>,
    full_palette: Option<PalettePreset>,
}

static OS_CACHE: RwLock<Option<OsSnapshot>> = RwLock::new(None);

#[cfg(feature = "os-theme")]
impl From<&origiri_theme::os::OsTheme> for OsSnapshot {
    fn from(os: &origiri_theme::os::OsTheme) -> Self {
        Self {
            is_dark: os.color_scheme == origiri_theme::os::ColorScheme::Dark,
            accent: os.accent,
            full_palette: os.full_palette,
        }
    }
}

fn detect_os_theme() -> OsSnapshot {
    #[cfg(feature = "os-theme")]
    {
        OsSnapshot::from(&origiri_theme::os::detect())
    }
    #[cfg(not(feature = "os-theme"))]
    {
        OsSnapshot {
            is_dark: true,
            accent: None,
            full_palette: None,
        }
    }
}

fn cached_os_theme() -> OsSnapshot {
    if let Some(snapshot) = *OS_CACHE.read().unwrap_or_else(|e| e.into_inner()) {
        return snapshot;
    }
    let mut guard = OS_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(snapshot) = *guard {
        return snapshot;
    }
    let snapshot = detect_os_theme();
    *guard = Some(snapshot);
    snapshot
}

/// Updates the cached OS theme snapshot from an OS watcher notification without re-detecting.
#[cfg(feature = "os-theme")]
pub fn update_os_theme(os: &origiri_theme::os::OsTheme) {
    let mut guard = OS_CACHE.write().unwrap_or_else(|e| e.into_inner());
    *guard = Some(OsSnapshot::from(os));
}

fn resolve_theme_with_os(
    settings: &Settings,
    os: OsSnapshot,
    backdrop: bool,
) -> (ResolvedTheme, bool) {
    let variant_id = resolve_variant_id(&settings.theme_scheme, &settings.theme_variant, os.is_dark);

    let preset_override = if settings.theme_scheme == "system" {
        os.full_palette
    } else {
        None
    };

    let accent = match settings.accent_color.trim() {
        "system" => os.accent,
        "default" | "" => None,
        hex => RgbColor::from_hex(hex),
    };

    let (animation_speed, animations_enabled) =
        animation_speed_from_str(&settings.animation_speed);

    let theme_settings = ThemeSettings {
        variant: variant_id.to_string(),
        accent,
        preset_override,
        corner_radius: corner_radius_from_str(&settings.corner_radius),
        border_width: border_width_from_str(&settings.border_width),
        animation_speed,
        animations_enabled,
        ui_scale: ui_scale_from_str(&settings.ui_scale),
        backdrop,
        ..Default::default()
    };

    let is_dark = if settings.theme_scheme == "system" {
        os.is_dark
    } else {
        palette::is_dark_variant(variant_id)
    };

    (origiri_theme::resolve(&theme_settings), is_dark)
}

/// The theme the user settings pick, and whether it is dark (for synchronizing the page
/// engine). When `backdrop` is `true`, `window_background` becomes transparent so a
/// system backdrop (e.g. Windows Mica) can show through.
pub fn resolve_theme(settings: &Settings, backdrop: bool) -> (ResolvedTheme, bool) {
    resolve_theme_with_os(settings, cached_os_theme(), backdrop)
}

/// Pushes a resolved theme into the window's `Tokens` global.
pub fn push_to_tokens(tokens: &Tokens, resolved: &ResolvedTheme) {
    origiri::push_color_tokens!(&tokens, resolved.colors, color);

    tokens.set_corner_radius(resolved.shape.corner_radius_px);
    tokens.set_border_width(resolved.shape.border_width_px);

    tokens.set_spacing_small(resolved.spacing.small_px);
    tokens.set_spacing_medium(resolved.spacing.medium_px);
    tokens.set_spacing_large(resolved.spacing.large_px);

    tokens.set_anim_very_short(resolved.animation.very_short_ms);
    tokens.set_anim_short(resolved.animation.short_ms);
    tokens.set_anim_long(resolved.animation.long_ms);
    tokens.set_anim_very_long(resolved.animation.very_long_ms);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_resolution_covers_all_schemes() {
        assert_eq!(resolve_variant_id("system", "light", true), "dark");
        assert_eq!(resolve_variant_id("system", "dark", false), "light");

        assert_eq!(resolve_variant_id("origiri", "dark", false), "dark");
        assert_eq!(resolve_variant_id("origiri", "light", true), "light");
        assert_eq!(
            resolve_variant_id("origiri", "origiri-rice-card", false),
            "origiri-rice-card"
        );

        assert_eq!(resolve_variant_id("fluent", "dark", false), "fluent-dark");
        assert_eq!(resolve_variant_id("fluent", "light", true), "fluent-light");

        assert_eq!(resolve_variant_id("blender", "dark", false), "blender-dark");
        assert_eq!(resolve_variant_id("blender", "light", true), "blender-light");

        assert_eq!(resolve_variant_id("tokyonight", "dark", false), "tokyonight-night");
        assert_eq!(resolve_variant_id("tokyonight", "light", true), "tokyonight-day");

        assert_eq!(resolve_variant_id("catppuccin", "dark", false), "catppuccin-mocha");
        assert_eq!(resolve_variant_id("catppuccin", "light", true), "catppuccin-latte");

        assert_eq!(resolve_variant_id("flexoki", "dark", false), "flexoki-dark");
        assert_eq!(resolve_variant_id("flexoki", "light", true), "flexoki-light");

        assert_eq!(resolve_variant_id("unknown", "light", true), "light");
        assert_eq!(resolve_variant_id("unknown", "dark", false), "dark");
    }

    #[test]
    fn shape_scale_and_animation_parsing() {
        assert_eq!(corner_radius_from_str("disabled"), CornerRadius::Disabled);
        assert_eq!(corner_radius_from_str("small"), CornerRadius::Small);
        assert_eq!(corner_radius_from_str("medium"), CornerRadius::Medium);
        assert_eq!(corner_radius_from_str("large"), CornerRadius::Large);
        assert_eq!(corner_radius_from_str("circle"), CornerRadius::Circle);
        assert_eq!(corner_radius_from_str("other"), CornerRadius::Small);

        assert_eq!(border_width_from_str("disabled"), BorderWidth::Disabled);
        assert_eq!(border_width_from_str("thin"), BorderWidth::Thin);
        assert_eq!(border_width_from_str("default"), BorderWidth::Default);
        assert_eq!(border_width_from_str("thick"), BorderWidth::Thick);
        assert_eq!(border_width_from_str("other"), BorderWidth::Default);

        assert_eq!(ui_scale_from_str("0.8"), 0.8);
        assert_eq!(ui_scale_from_str("1.0"), 1.0);
        assert_eq!(ui_scale_from_str("1.2"), 1.2);
        assert_eq!(ui_scale_from_str("1.5"), 1.5);
        assert_eq!(ui_scale_from_str("-1.0"), 1.0);
        assert_eq!(ui_scale_from_str("invalid"), 1.0);

        assert_eq!(animation_speed_from_str("none"), (AnimationSpeed::Normal, false));
        assert_eq!(animation_speed_from_str("fast"), (AnimationSpeed::Fast, true));
        assert_eq!(animation_speed_from_str("normal"), (AnimationSpeed::Normal, true));
        assert_eq!(animation_speed_from_str("slow"), (AnimationSpeed::Slow, true));
        assert_eq!(animation_speed_from_str("other"), (AnimationSpeed::Normal, true));
    }

    #[test]
    fn resolve_theme_applies_tokens_and_os_overrides() {
        let os_accent = RgbColor::new(0x11, 0x22, 0x33);
        let custom_palette = palette::LIGHT_PRESET;

        // Default settings resolve to Origiri Dark.
        let (resolved, is_dark) = resolve_theme_with_os(
            &Settings::default(),
            OsSnapshot {
                is_dark: false,
                accent: Some(os_accent),
                full_palette: Some(custom_palette),
            },
            false,
        );
        assert!(is_dark);
        assert_eq!(resolved.shape.corner_radius_px, 4.0);
        assert_eq!(resolved.shape.border_width_px, 1.0);
        assert_eq!(resolved.spacing.medium_px, 8.0);
        assert!(resolved.animation.enabled);

        // System scheme follows OS dark flag & full palette; system accent uses OS accent.
        let system_settings = Settings {
            theme_scheme: "system".into(),
            accent_color: "system".into(),
            corner_radius: "circle".into(),
            border_width: "thick".into(),
            ui_scale: "1.5".into(),
            animation_speed: "none".into(),
            ..Settings::default()
        };
        let (resolved, is_dark) = resolve_theme_with_os(
            &system_settings,
            OsSnapshot {
                is_dark: false,
                accent: Some(os_accent),
                full_palette: Some(custom_palette),
            },
            false,
        );
        assert!(!is_dark);
        assert_eq!(resolved.colors.accent, Rgba::opaque(os_accent));
        assert_eq!(resolved.colors.background, Rgba::opaque(custom_palette.base));
        assert_eq!(resolved.shape.corner_radius_px, 9999.0);
        assert_eq!(resolved.shape.border_width_px, 2.0);
        assert_eq!(resolved.spacing.small_px, 6.0);
        assert_eq!(resolved.spacing.medium_px, 12.0);
        assert_eq!(resolved.spacing.large_px, 24.0);
        assert!(!resolved.animation.enabled);
        assert_eq!(resolved.animation.short_ms, 0);

        // Custom hex accent + light variant on Catppuccin.
        let custom_settings = Settings {
            theme_scheme: "catppuccin".into(),
            theme_variant: "light".into(),
            accent_color: "#3b82f6".into(),
            border_width: "disabled".into(),
            animation_speed: "fast".into(),
            ..Settings::default()
        };
        let (resolved, is_dark) = resolve_theme_with_os(
            &custom_settings,
            OsSnapshot {
                is_dark: true,
                accent: Some(os_accent),
                full_palette: None,
            },
            false,
        );
        assert!(!is_dark);
        assert_eq!(resolved.colors.accent, Rgba::opaque(RgbColor::new(0x3b, 0x82, 0xf6)));
        assert_eq!(resolved.shape.border_width_px, 0.0);
        assert!(resolved.animation.enabled);
        assert_eq!(resolved.animation.very_long_ms, 250);
    }

    #[test]
    fn resolve_theme_backdrop_controls_window_background_alpha() {
        let os = OsSnapshot {
            is_dark: true,
            accent: None,
            full_palette: None,
        };
        let (with_backdrop, _) = resolve_theme_with_os(&Settings::default(), os, true);
        assert_eq!(with_backdrop.colors.window_background.a, 0);

        let os = OsSnapshot {
            is_dark: true,
            accent: None,
            full_palette: None,
        };
        let (without_backdrop, _) = resolve_theme_with_os(&Settings::default(), os, false);
        assert_eq!(without_backdrop.colors.window_background.a, 255);
    }

    #[cfg(feature = "os-theme")]
    #[test]
    fn update_os_theme_updates_cache_without_redetecting() {
        let os_accent = RgbColor::new(0x12, 0x34, 0x56);
        update_os_theme(&origiri_theme::os::OsTheme {
            color_scheme: origiri_theme::os::ColorScheme::Light,
            accent: Some(os_accent),
            full_palette: Some(palette::LIGHT_PRESET),
        });
        assert!(system_scheme_available());

        let settings = Settings {
            theme_scheme: "system".into(),
            accent_color: "system".into(),
            ..Settings::default()
        };
        let (resolved, is_dark) = resolve_theme(&settings, false);
        assert!(!is_dark);
        assert_eq!(resolved.colors.accent, Rgba::opaque(os_accent));
    }
}
