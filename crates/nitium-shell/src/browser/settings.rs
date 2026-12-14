//! Live settings synchronization, persistence, appearance updates, and browsing data clearing.

use nitium_core::input::InternalPage;
use nitium_settings::{SEARCH_PRESETS, Settings};
use nitium_store::settings::SettingsExt;

use super::BrowserApp;

impl BrowserApp {
    // -- Settings (live auto-save) -------------------------------------------

    pub(super) fn sync_settings_ui(&self) {
        let Some(browser) = self.settings_ui() else {
            return;
        };
        let settings = self.settings.borrow();
        browser.set_settings_home_url(settings.home_url.as_str().into());
        browser.set_settings_search_url(settings.search_url.as_str().into());
        browser.set_settings_search_preset(
            settings
                .search_preset_index()
                .unwrap_or(SEARCH_PRESETS.len()) as i32,
        );
        browser.set_settings_restore_session(settings.restore_session);
        browser.set_settings_theme_scheme(settings.theme_scheme.as_str().into());
        browser.set_settings_theme_variant(settings.theme_variant.as_str().into());
        browser.set_settings_accent_color(settings.accent_color.as_str().into());
        browser.set_settings_corner_radius(settings.corner_radius.as_str().into());
        browser.set_settings_border_width(settings.border_width.as_str().into());
        browser.set_settings_ui_scale(settings.ui_scale.as_str().into());
        browser.set_settings_animation_speed(settings.animation_speed.as_str().into());
        browser.set_settings_tab_bar_layout(settings.tab_bar_layout.as_str().into());
        browser.set_settings_download_dir(settings.download_dir.as_str().into());
        browser.set_settings_remote_debugging(settings.remote_debugging);
        if let Some(library) = self.library() {
            library.set_bookmarks_view_mode(settings.bookmarks_view_mode.as_str().into());
            library.set_bookmarks_card_size(settings.bookmarks_card_size.as_str().into());
            library.set_bookmarks_show_thumbnails(settings.bookmarks_show_thumbnails);
        }
    }

    pub(super) fn persist_settings(&self, status: &str) {
        {
            let mut settings = self.settings.borrow_mut();
            let sanitized = settings.clone().sanitized();
            *settings = sanitized;
            if let Some(profile) = self.profile.as_ref() {
                if let Err(err) = settings.save(profile) {
                    eprintln!("nitium: cannot save settings: {err}");
                }
            }
        }
        self.sync_settings_ui();
        if let Some(browser) = self.settings_ui() {
            browser.set_settings_status(status.into());
        }
        self.for_each_peer(|peer| {
            peer.sync_settings_ui();
            peer.apply_current_theme();
        });
    }

    /// Re-resolves and applies the current theme (e.g. when an OS theme watcher fires).
    pub fn refresh_theme(&self) {
        self.apply_current_theme();
    }

    pub(super) fn apply_current_theme(&self) {
        let is_dark = {
            let settings = self.settings.borrow();
            if let Some(tokens) = self.tokens() {
                self.host.apply_theme(&tokens, &settings)
            } else {
                crate::theme::resolve_theme(&settings, (self.host.backdrop)()).1
            }
        };
        self.dark_mode.set(is_dark);
        self.with_engine(|engine| engine.set_theme(is_dark));
    }

    pub(super) fn update_appearance(&self, edit: impl FnOnce(&mut Settings)) {
        edit(&mut self.settings.borrow_mut());
        self.persist_settings("Saved.");
        self.apply_current_theme();
    }

    pub(super) fn set_home_url(&self, url: &str) {
        if let Err(err) = Settings::validate_home_url(url) {
            if let Some(browser) = self.settings_ui() {
                browser.set_settings_status(err.to_string().into());
            }
            return;
        }
        self.settings.borrow_mut().home_url = url.trim().to_string();
        self.persist_settings("Saved.");
    }

    pub(super) fn set_search_url(&self, url: &str) {
        if let Err(err) = Settings::validate_search_url(url) {
            if let Some(browser) = self.settings_ui() {
                browser.set_settings_status(err.to_string().into());
            }
            return;
        }
        self.settings.borrow_mut().search_url = url.trim().to_string();
        self.persist_settings("Saved.");
    }

    pub(super) fn select_search_preset(&self, index: usize) {
        if self.settings.borrow_mut().set_search_preset(index) {
            self.persist_settings("Saved.");
        } else if let Some(browser) = self.settings_ui() {
            browser.set_settings_search_preset(SEARCH_PRESETS.len() as i32);
        }
    }

    pub(super) fn set_restore_session(&self, restore: bool) {
        self.settings.borrow_mut().restore_session = restore;
        self.persist_settings("Saved.");
    }

    pub(super) fn set_remote_debugging(&self, enabled: bool) {
        self.settings.borrow_mut().remote_debugging = enabled;
        self.persist_settings("Saved. Takes effect on next start.");
    }

    pub(super) fn set_theme_scheme(&self, scheme: &str) {
        self.update_appearance(|s| {
            s.theme_scheme = scheme.to_string();
            if s.theme_scheme != "origiri" && s.theme_variant == "origiri-rice-card" {
                s.theme_variant = "dark".to_string();
            }
        });
    }

    pub(super) fn set_theme_variant(&self, variant: &str) {
        self.update_appearance(|s| s.theme_variant = variant.to_string());
    }

    pub(super) fn set_accent_color(&self, color: &str) {
        self.update_appearance(|s| s.accent_color = color.to_string());
    }

    pub(super) fn set_corner_radius(&self, radius: &str) {
        self.update_appearance(|s| s.corner_radius = radius.to_string());
    }

    pub(super) fn set_border_width(&self, width: &str) {
        self.update_appearance(|s| s.border_width = width.to_string());
    }

    pub(super) fn set_ui_scale(&self, scale: &str) {
        self.update_appearance(|s| s.ui_scale = scale.to_string());
    }

    pub(super) fn set_animation_speed(&self, speed: &str) {
        self.update_appearance(|s| s.animation_speed = speed.to_string());
    }

    pub(super) fn set_tab_bar_layout(&self, layout: &str) {
        self.settings.borrow_mut().tab_bar_layout = layout.to_string();
        self.persist_settings("Saved.");
        if self.settings.borrow().tab_bar_layout == "vertical"
            && let Some(browser) = self.browser()
        {
            browser.set_sidebar_open(true);
        }
    }

    pub(super) fn reset_appearance(&self) {
        self.update_appearance(Settings::reset_appearance);
    }

    pub(super) fn clear_history(&self) {
        self.history.borrow_mut().clear();
        if let Some(settings_ui) = self.settings_ui() {
            settings_ui.set_settings_status("Browsing history cleared.".into());
        }
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::History.id()
            && let Some(library) = self.library()
        {
            let filter = library.get_history_filter();
            self.populate_history(filter.as_str());
        }
    }

    pub(super) fn clear_bookmarks(&self) {
        self.bookmarks.borrow_mut().clear();
        if let Some(profile) = self.profile.as_ref() {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(settings_ui) = self.settings_ui() {
            settings_ui.set_settings_status("Bookmarks cleared.".into());
        }
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::Bookmarks.id()
            && let Some(library) = self.library()
        {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    pub(super) fn clear_browsing_data(&self) {
        self.with_engine(|engine| engine.clear_browsing_data());
        self.favicons.clear();
        self.favicon_images.borrow_mut().clear();
        self.rebuild_tabs_model();
        if let Some(browser) = self.settings_ui() {
            browser.set_settings_status("Cookies and cache cleared.".into());
        }
    }

    // -- Context menu customization -----------------------------------------

    pub(super) fn sync_menu_editor_ui(&self) {
        let ctx = *self.menu_editor_context.borrow();
        let cfg = self.menu_config.borrow();
        let current = cfg.items(ctx);

        let item_rows: Vec<crate::MenuEditorItem> = current
            .iter()
            .map(|spec| match spec {
                nitium_core::menus::MenuEntrySpec::Separator => crate::MenuEditorItem {
                    id: nitium_core::menus::MenuEntrySpec::SEPARATOR_TOKEN.into(),
                    label: "Separator".into(),
                    icon: slint::SharedString::new(),
                    separator: true,
                },
                nitium_core::menus::MenuEntrySpec::Command(cmd) => crate::MenuEditorItem {
                    id: cmd.id().into(),
                    label: cmd.default_label().into(),
                    icon: cmd.icon().into(),
                    separator: false,
                },
            })
            .collect();
        self.menu_editor_items.set_vec(item_rows);

        let present: std::collections::HashSet<nitium_core::menus::MenuCommand> = current
            .iter()
            .filter_map(|spec| match spec {
                nitium_core::menus::MenuEntrySpec::Command(cmd) => Some(*cmd),
                nitium_core::menus::MenuEntrySpec::Separator => None,
            })
            .collect();
        let available_rows: Vec<crate::MenuCommandOption> =
            nitium_core::menus::MenuCommand::available_for(ctx)
                .iter()
                .filter(|cmd| !present.contains(cmd))
                .map(|cmd| crate::MenuCommandOption {
                    id: cmd.id().into(),
                    label: cmd.default_label().into(),
                    icon: cmd.icon().into(),
                })
                .collect();
        self.menu_editor_available.set_vec(available_rows);

        if let Some(settings_ui) = self.settings_ui() {
            settings_ui.set_menu_editor_context(ctx.id().into());
        }
    }

    fn save_menu_config_and_sync(&self) {
        if let Some(profile) = self.profile.as_ref()
            && let Err(err) =
                nitium_store::menus::save_menu_config(profile, &self.menu_config.borrow())
        {
            eprintln!("nitium: cannot save menus.ctmt: {err}");
        }
        self.sync_menu_editor_ui();
        self.for_each_peer(BrowserApp::sync_menu_editor_ui);
    }

    pub(super) fn select_menu_editor_context(&self, ctx_id: &str) {
        let Some(ctx) = nitium_core::menus::MenuContext::from_id(ctx_id) else {
            return;
        };
        *self.menu_editor_context.borrow_mut() = ctx;
        self.sync_menu_editor_ui();
    }

    pub(super) fn menu_editor_move(&self, index: usize, delta: isize) {
        let ctx = *self.menu_editor_context.borrow();
        if self.menu_config.borrow_mut().move_item(ctx, index, delta) {
            self.save_menu_config_and_sync();
        }
    }

    pub(super) fn menu_editor_remove(&self, index: usize) {
        let ctx = *self.menu_editor_context.borrow();
        if self.menu_config.borrow_mut().remove_item(ctx, index) {
            self.save_menu_config_and_sync();
        }
    }

    pub(super) fn menu_editor_add_command(&self, cmd_id: &str) {
        let Some(cmd) = nitium_core::menus::MenuCommand::from_id(cmd_id) else {
            return;
        };
        let ctx = *self.menu_editor_context.borrow();
        self.menu_config.borrow_mut().push_command(ctx, cmd);
        self.save_menu_config_and_sync();
    }

    pub(super) fn menu_editor_add_separator(&self) {
        let ctx = *self.menu_editor_context.borrow();
        self.menu_config.borrow_mut().push_separator(ctx);
        self.save_menu_config_and_sync();
    }

    pub(super) fn menu_editor_reset_context(&self) {
        let ctx = *self.menu_editor_context.borrow();
        self.menu_config.borrow_mut().reset_context(ctx);
        self.save_menu_config_and_sync();
    }
}
