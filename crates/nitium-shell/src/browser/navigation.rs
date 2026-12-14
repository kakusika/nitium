//! Address bar navigation, suggestions, keyboard shortcuts, IME bridging, zoom, and find-in-page.

use std::time::Duration;

use nitium_webview::controls::DeviceRect;
use nitium_core::find::{self, FindCommand};
use nitium_webview::ime::ImeAction;
use nitium_core::input::{self, InternalPage};
use nitium_store::notes;
use nitium_core::shortcuts::{self, Modifiers, Shortcut};
use nitium_core::unix_now;
use nitium_core::zoom;
use slint::platform::Key;
use slint::{Model, ModelRc, SharedString, VecModel};

use crate::SuggestionInfo;

use super::{BrowserApp, IME_SETTLE_DELAY, MAX_SUGGESTIONS};

impl BrowserApp {
    // -- Navigation ---------------------------------------------------------

    /// Loads whatever the user typed (URL, domain or search terms) in the active tab.
    pub(super) fn navigate(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let url = input::resolve(text, &self.settings.borrow().search_url);
        self.clear_suggestions();

        let active = self.active_tab_entry();
        let Some(entry) = active else {
            self.open_tab(&url, true);
            return;
        };

        if let Some(page) = InternalPage::from_url(&url) {
            let new_id = if entry.loaded {
                self.discard_tab_controls(entry.id);
                self.with_engine(|engine| engine.close_tab(entry.id));
                self.shared_tabs.borrow_mut().clear_live_owner(entry.id);
                Some(self.next_lazy_id())
            } else {
                None
            };
            let updated = self.with_active_list_mut(|list| {
                list.convert_to_internal(entry.id, new_id, page)
                    .map(|(index, e)| (index, self.to_tab_info(e), e.id))
            });
            if let Some((index, row, target_id)) = updated {
                self.tabs.set_row_data(index, row);
                self.reset_internal_page_ephemeral_ui(page);
                self.show_tab(target_id, false);
                let ws_id = self.active_workspace_id();
                self.sync_peers_for_workspace(&ws_id);
                self.save_session();
            }
            return;
        }

        if let Some(note_id) = input::parse_note_id(&url) {
            let note_url = input::note_url(note_id);
            let title = self
                .notes
                .borrow_mut()
                .get_or_create(note_id, self.profile.as_ref(), unix_now())
                .map(|n| n.display_title().to_string())
                .unwrap_or_else(|| notes::UNTITLED_NOTE_TITLE.to_string());
            let new_id = if entry.loaded {
                self.discard_tab_controls(entry.id);
                self.with_engine(|engine| engine.close_tab(entry.id));
                self.shared_tabs.borrow_mut().clear_live_owner(entry.id);
                Some(self.next_lazy_id())
            } else {
                None
            };
            let updated = self.with_active_list_mut(|list| {
                list.convert_to_note(entry.id, new_id, &note_url, &title)
                    .map(|(index, e)| (index, self.to_tab_info(e), e.id))
            });
            if let Some((index, row, target_id)) = updated {
                self.tabs.set_row_data(index, row);
                self.show_tab(target_id, false);
                let ws_id = self.active_workspace_id();
                self.sync_peers_for_workspace(&ws_id);
                self.save_session();
            }
            return;
        }

        if url.starts_with("file://") && self.should_open_in_image_viewer(&url) {
            let title = std::path::Path::new(
                url::Url::parse(&url)
                    .ok()
                    .and_then(|u| u.to_file_path().ok())
                    .as_deref()
                    .unwrap_or_else(|| std::path::Path::new("Image")),
            )
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Image")
            .to_string();
            self.update_row(entry.id, |e| {
                e.url = url.clone();
                e.title = title;
                e.loading = false;
            });
            self.open_image_viewer(&url);
            self.sync_active(true);
            return;
        }

        if !entry.loaded {
            let live_id = self
                .engine
                .borrow()
                .as_ref()
                .map(|e| e.open_tab(&url, false));
            if let Some(live_id) = live_id {
                let updated = self.with_active_list_mut(|list| {
                    list.convert_to_web(entry.id, live_id, &url)
                        .map(|(index, e)| (index, self.to_tab_info(e)))
                });
                if let Some((index, row)) = updated {
                    self.shared_tabs
                        .borrow_mut()
                        .replace_live_owner(entry.id, live_id, self.window_id);
                    self.tabs.set_row_data(index, row);
                    self.show_tab(live_id, false);
                    let ws_id = self.active_workspace_id();
                    self.sync_peers_for_workspace(&ws_id);
                }
            }
            return;
        }

        if let Some(browser) = self.browser()
            && browser.get_active_page() == "start"
        {
            browser.set_active_page(SharedString::new());
        }
        self.with_engine(|engine| engine.load_url(&url));
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }


    /// Bookmarks first, then history, without duplicates.
    pub(super) fn suggestions_for(&self, text: &str) -> Vec<SuggestionInfo> {
        let bookmarks = self.bookmarks.borrow();
        let history = self.history.borrow();
        nitium_store::suggestions::collect(&bookmarks, &history, text, MAX_SUGGESTIONS)
            .into_iter()
            .map(|s| SuggestionInfo {
                title: s.title.into(),
                url: s.url.into(),
            })
            .collect()
    }

    pub(super) fn address_edited(&self, text: &str) {
        self.set_suggestions(self.suggestions_for(text));
    }

    pub(super) fn clear_suggestions(&self) {
        self.set_suggestions(Vec::new());
    }

    pub(super) fn set_suggestions(&self, suggestions: Vec<SuggestionInfo>) {
        if let Some(browser) = self.browser() {
            browser.set_suggestions(ModelRc::new(VecModel::from(suggestions)));
            browser.set_suggestion_index(-1);
        }
    }

    // -- Shortcuts ----------------------------------------------------------

    /// Returns true when the key was consumed by the application.
    pub(super) fn handle_shortcut(&self, event: &slint::language::KeyEvent) -> bool {
        // Escape in the address bar abandons the edit and returns to the page.
        if event.text == SharedString::from(Key::Escape) {
            let Some(browser) = self.browser() else {
                return false;
            };
            if self.controls().is_some_and(|c| c.get_menu_visible()) {
                self.menu_dismiss();
                return true;
            }
            if browser.get_address_focused() {
                self.clear_suggestions();
                self.sync_active(true);
                if self.is_active_internal_page() {
                    browser.set_address_focused(false);
                } else {
                    browser.invoke_focus_content();
                }
                return true;
            }
            if browser.get_find_focused() {
                self.close_find();
                return true;
            }
            return false;
        }

        let mods = Modifiers {
            control: event.modifiers.control,
            shift: event.modifiers.shift,
            alt: event.modifiers.alt,
            meta: event.modifiers.meta,
        };
        let Some(shortcut) = shortcuts::resolve(event.text.as_str(), mods) else {
            return false;
        };
        match shortcut {
            Shortcut::NewTab => self.new_tab(),
            Shortcut::CloseTab => {
                if let Some(id) = self.active_tab_id() {
                    self.close_tab(id);
                }
            }
            Shortcut::ReopenClosedTab => self.reopen_closed_tab(),
            Shortcut::FocusAddress => {
                if let Some(browser) = self.browser() {
                    browser.invoke_focus_address();
                }
            }
            Shortcut::ToggleBookmark => self.open_bookmark_popover(),
            Shortcut::ZoomIn => self.zoom_by(zoom::zoom_in),
            Shortcut::ZoomOut => self.zoom_by(zoom::zoom_out),
            Shortcut::ZoomReset => self.zoom_by(|_| zoom::DEFAULT),
            Shortcut::Find => self.open_find(),
            Shortcut::FindNext => self.find_step(true),
            Shortcut::FindPrevious => self.find_step(false),
            Shortcut::Reload => self.with_web_engine(|engine| engine.reload()),
            Shortcut::Back => self.with_web_engine(|engine| engine.go_back()),
            Shortcut::Forward => self.with_web_engine(|engine| engine.go_forward()),
            Shortcut::NextTab => self.select_relative(1),
            Shortcut::PreviousTab => self.select_relative(-1),
            Shortcut::TogglePinTab => self.toggle_pin_active_tab(),
            Shortcut::PreviousWorkspace => self.switch_workspace_relative(-1),
            Shortcut::NextWorkspace => self.switch_workspace_relative(1),
            Shortcut::ToggleSidebar => self.toggle_sidebar(),
            Shortcut::SelectTab(index) => self.select_index(index),
            Shortcut::SelectLastTab => {
                let last = self.with_active_list(|list| list.last_id());
                if let Some(id) = last {
                    self.select_tab(id);
                }
            }
            Shortcut::Settings => self.open_internal_page(InternalPage::Settings),
            Shortcut::Bookmarks => self.open_internal_page(InternalPage::Bookmarks),
            Shortcut::History => self.open_internal_page(InternalPage::History),
            Shortcut::Downloads => self.open_internal_page(InternalPage::Downloads),
            Shortcut::NewWindow => self.host.open_new_window(Vec::new()),
            Shortcut::Notes => self.open_internal_page(InternalPage::Notes),
            Shortcut::NewNote => self.create_and_open_note(),
        }
        true
    }

    // -- Input method -----------------------------------------------------------

    /// A text field in the page gained (`Some`) or lost (`None`) focus.
    pub(super) fn set_ime_field(&self, field: Option<DeviceRect>) {
        if let Some(webview) = self.webview() {
            match field {
                Some(area) => {
                    // The engine reports device pixels; the UI works in logical ones.
                    let scale = self.host.scale_factor();
                    webview.set_ime_x(area.x / scale);
                    webview.set_ime_y(area.y / scale);
                    webview.set_ime_width(area.width / scale);
                    webview.set_ime_height(area.height / scale);
                    webview.set_ime_active(true);
                }
                None => {
                    webview.set_ime_active(false);
                    self.ime.borrow_mut().reset();
                }
            }
        }
    }

    pub(super) fn ime_preedit(&self, text: &str) {
        let actions = self.ime.borrow_mut().preedit(text);
        self.apply_ime(actions);
        if text.is_empty() {
            // Toolkits disagree on whether "preedit cleared" comes before or after the
            // commit, so only treat it as a cancellation if no commit follows shortly.
            let weak = self.weak_self.clone();
            slint::Timer::single_shot(IME_SETTLE_DELAY, move || {
                if let Some(this) = weak.upgrade() {
                    let actions = this.ime.borrow_mut().settle();
                    this.apply_ime(actions);
                }
            });
        }
    }

    pub(super) fn ime_commit(&self, text: &str) {
        let actions = self.ime.borrow_mut().commit(text);
        self.apply_ime(actions);
    }

    pub(super) fn apply_ime(&self, actions: Vec<ImeAction>) {
        if actions.is_empty() {
            return;
        }
        self.with_engine(|engine| {
            for action in &actions {
                engine.ime(action);
            }
        });
    }

    // -- Zoom ---------------------------------------------------------------------

    /// Sets the active page's zoom to `next(current)`.
    pub(super) fn zoom_by(&self, next: impl FnOnce(f32) -> f32) {
        if self.is_active_internal_page() {
            return;
        }
        let current = self.engine.borrow().as_ref().map(|engine| engine.zoom());
        let Some(current) = current else {
            return;
        };
        self.with_engine(|engine| engine.set_zoom(next(current)));
        self.sync_active(false);
    }

    // -- Find in page ---------------------------------------------------------------

    pub(super) fn open_find(&self) {
        if self.is_active_internal_page() {
            return;
        }
        let Some(browser) = self.browser() else {
            return;
        };
        browser.set_find_open(true);
        // The bar only becomes visible, hence focusable, once this change has been applied.
        let weak_browser = self.browser.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(browser) = weak_browser.upgrade() {
                browser.invoke_focus_find();
            }
        });
        let query = browser.get_find_text();
        if !query.is_empty() {
            self.find_search(query.as_str());
        }
    }

    pub(super) fn close_find(&self) {
        let Some(browser) = self.browser() else {
            return;
        };
        if !browser.get_find_open() {
            return;
        }
        browser.set_find_open(false);
        browser.set_find_status(SharedString::new());
        self.run_find(FindCommand::Clear);
        browser.invoke_focus_content();
    }

    pub(super) fn find_search(&self, query: &str) {
        if query.is_empty() {
            if let Some(browser) = self.browser() {
                browser.set_find_status(SharedString::new());
            }
            self.run_find(FindCommand::Clear);
            return;
        }
        // Smart case: a query with a capital letter is matched case-sensitively.
        let case_sensitive = query.chars().any(char::is_uppercase);
        self.run_find(FindCommand::Search {
            query,
            case_sensitive,
        });
    }

    /// Next/previous match; opens the bar first if it is closed.
    pub(super) fn find_step(&self, forward: bool) {
        let is_open = self.browser().map_or(false, |b| b.get_find_open());
        if !is_open {
            self.open_find();
            return;
        }
        self.run_find(if forward {
            FindCommand::Next
        } else {
            FindCommand::Previous
        });
    }

    pub(super) fn run_find(&self, command: FindCommand<'_>) {
        let script = find::script(command);
        let wants_status = !matches!(command, FindCommand::Clear);
        let weak = self.weak_self.clone();
        self.with_engine(|engine| {
            engine.evaluate_script(
                &script,
                Box::new(move |answer| {
                    if !wants_status {
                        return;
                    }
                    if let Some(this) = weak.upgrade() {
                        this.show_find_status(answer);
                    }
                }),
            );
        });
    }

    pub(super) fn show_find_status(&self, answer: Option<String>) {
        let Some(browser) = self.browser() else {
            return;
        };
        let text = match answer {
            // The script could not run (page still loading, …): show nothing.
            None => String::new(),
            _ if !browser.get_find_open() || browser.get_find_text().is_empty() => {
                String::new()
            }
            Some(answer) => {
                let status = find::parse_status(&answer);
                if status.total == 0 {
                    "No matches".to_string()
                } else {
                    format!("{}/{}", status.current, status.total)
                }
            }
        };
        browser.set_find_status(text.into());
    }

}
