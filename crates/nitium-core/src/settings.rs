//! User settings (`settings.ctmt`).

use std::io;

pub use nitium_settings::*;

use crate::profile::Profile;

pub trait SettingsExt {
    fn load(profile: &Profile) -> Self;
    fn save(&self, profile: &Profile) -> io::Result<()>;
}

impl SettingsExt for Settings {
    fn load(profile: &Profile) -> Self {
        Self::load_from_path(&profile.settings_path())
    }

    fn save(&self, profile: &Profile) -> io::Result<()> {
        self.save_to_path(&profile.settings_path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::test_util::scratch_dir;

    #[test]
    fn defaults_are_usable() {
        let settings = Settings::default();
        assert!(settings.search_url.contains("%s"));
        assert!(settings.restore_session);
        assert!(SEARCH_PRESETS.iter().all(|preset| preset.url_template.contains("%s")));
    }

    #[test]
    fn first_run_uses_defaults() {
        let profile = Profile::from_dir(scratch_dir("settings-first-run"));
        assert_eq!(Settings::load(&profile), Settings::default());
    }

    #[test]
    fn round_trip() {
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
            remote_debugging: true,
        };
        settings.save(&profile).expect("save");
        assert_eq!(Settings::load(&profile), settings);
    }

    #[test]
    fn partial_files_fill_in_defaults() {
        let dir = scratch_dir("settings-partial");
        std::fs::write(dir.join("settings.ctmt"), "home_url: \"https://a.test\"\n")
            .expect("write");
        let settings = Settings::load(&Profile::from_dir(dir));
        assert_eq!(settings.home_url, "https://a.test");
        assert_eq!(settings.search_url, Settings::default().search_url);
        assert_eq!(settings.theme_scheme, Settings::default().theme_scheme);
        assert_eq!(settings.theme_variant, Settings::default().theme_variant);
        assert_eq!(settings.accent_color, Settings::default().accent_color);
        assert_eq!(settings.border_width, Settings::default().border_width);
        assert_eq!(settings.ui_scale, Settings::default().ui_scale);
        assert_eq!(settings.animation_speed, Settings::default().animation_speed);
    }

    #[test]
    fn broken_values_are_repaired() {
        let settings = Settings {
            home_url: "  ".into(),
            search_url: "https://no-placeholder.test/".into(),
            restore_session: true,
            theme_scheme: "   ".into(),
            theme_variant: "nonsense".into(),
            accent_color: "invalid".into(),
            corner_radius: "".into(),
            border_width: "none".into(),
            ui_scale: "0".into(),
            animation_speed: "".into(),
            tab_bar_layout: "invalid".into(),
            remote_debugging: false,
        }
        .sanitized();
        assert_eq!(settings, Settings::default());
    }
}
