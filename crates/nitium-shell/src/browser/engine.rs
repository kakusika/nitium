//! Web engine lifecycle: deferred WGPU initialization and engine-to-UI event dispatch.

use std::rc::Rc;
use std::time::Duration;

use nitium_core::input::{self, BLANK_URL, InternalPage};
use nitium_store::notes;
use nitium_core::unix_now;

use nitium_webview::{BrowserEvent, EngineConfig};

use super::{BrowserApp, WindowInitMode, trace_startup};

impl BrowserApp {
    /// Schedules engine creation on the first `RenderingSetup` so Frame 1 paints immediately.
    pub fn on_rendering_notifier(
        self: &Rc<Self>,
        state: &slint::RenderingState,
        graphics_api: &slint::GraphicsAPI,
    ) {
        if !matches!(state, slint::RenderingState::RenderingSetup)
            || self.engine_init_scheduled.get()
            || self.engine.borrow().is_some()
        {
            return;
        }
        let slint::GraphicsAPI::WGPU30 { device, queue, .. } = graphics_api else {
            eprintln!("nitium: GraphicsAPI is not WGPU30, got: {graphics_api:?}");
            return;
        };
        self.engine_init_scheduled.set(true);
        trace_startup("RenderingSetup (Frame 1 unblocked)");

        let device = device.clone();
        let queue = queue.clone();
        let weak = self.weak_self.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(this) = weak.upgrade() {
                this.init_engine(device, queue);
            }
        });
    }

    /// Creates the web engine and opens the startup tabs after Frame 1 has painted.
    pub(super) fn init_engine(
        &self,
        device: slint::wgpu_30::wgpu::Device,
        queue: slint::wgpu_30::wgpu::Queue,
    ) {
        if self.engine.borrow().is_some() {
            return;
        }
        let (width, height) = match self.webview() {
            Some(w) => (
                w.get_viewport_width().max(800.0),
                w.get_viewport_height().max(600.0),
            ),
            None => (800.0, 600.0),
        };
        let scale = self.host.scale_factor();
        let refresh_rate = self.host.refresh_rate();

        eprintln!(
            "nitium: Initializing web engine ({width}x{height} @ scale {scale}, {refresh_rate}Hz)..."
        );
        let weak = self.weak_self.clone();
        let config = EngineConfig {
            device,
            queue,
            viewport_width: width,
            viewport_height: height,
            scale_factor: scale,
            refresh_rate,
            profile_dir: self.profile.as_ref().map(|p| p.engine_dir()),
            adblock_dir: self.profile.as_ref().map(|p| p.adblock_dir()),
            download_dir: self.resolved_download_dir(),
            dark_mode: self.dark_mode.get(),
            remote_debugging: self.settings.borrow().remote_debugging,
        };
        let on_event: Box<dyn Fn(BrowserEvent)> = Box::new(move |event| {
            if let Some(this) = weak.upgrade() {
                this.handle_event(event);
            }
        });
        let engine = if let Some(parent) = self
            .parent_engine_owner
            .as_ref()
            .and_then(std::rc::Weak::upgrade)
        {
            let attached = parent
                .engine
                .borrow()
                .as_ref()
                .and_then(|e| e.attach_window(self.window_id, config, on_event));
            attached.ok_or_else(|| "primary web engine does not support attaching secondary windows".to_string())
        } else {
            (self.engine_factory)(config, on_event)
        };
        match engine {
            Ok(engine) => {
                *self.engine.borrow_mut() = Some(engine);
                if self.parent_engine_owner.is_none() {
                    (self.host.on_engine_ready)();
                }
            }
            Err(err) => {
                eprintln!("nitium: Failed to initialize web engine: {err}");
                return;
            }
        }
        trace_startup("ServoBrowser::new done");

        let init_mode = self.init_mode.borrow_mut().take();
        match init_mode {
            Some(WindowInitMode::PrimaryStartup { tabs, active }) => {
                if tabs.is_empty() {
                    self.new_tab();
                } else {
                    let active_idx = active.min(tabs.len() - 1);
                    let mut active_tab_id = None;
                    let active_ws_id = self.active_workspace_id();
                    for (index, tab) in tabs.iter().enumerate() {
                        let (meta_title, meta_note) =
                            self.resolve_restored_tab_meta(&active_ws_id, tab);
                        if index == active_idx {
                            if let Some(page) = InternalPage::from_url(&tab.url) {
                                let lazy_id = self.next_lazy_id();
                                self.push_lazy_tab_row(lazy_id, page.url(), page.title());
                                active_tab_id = Some(lazy_id);
                            } else if let Some(note_id) = input::parse_note_id(&tab.url) {
                                let lazy_id = self.next_lazy_id();
                                let title = self
                                    .notes
                                    .borrow()
                                    .get(note_id)
                                    .map(|n| n.display_title().to_string())
                                    .unwrap_or_else(|| {
                                        if tab.title.is_empty() {
                                            notes::UNTITLED_NOTE_TITLE.to_string()
                                        } else {
                                            tab.title.clone()
                                        }
                                    });
                                if let Some(home_url) = tab.pinned_home_url.as_deref() {
                                    self.push_lazy_pinned_tab_row(
                                        lazy_id, &tab.url, &title, home_url,
                                    );
                                } else {
                                    self.push_lazy_tab_row(lazy_id, &tab.url, &title);
                                }
                                if meta_title.is_some() || meta_note.is_some() {
                                    self.with_active_list_mut(|list| {
                                        list.set_tab_meta(lazy_id, meta_title, meta_note);
                                    });
                                }
                                active_tab_id = Some(lazy_id);
                            } else {
                                let live_id = self
                                    .engine
                                    .borrow()
                                    .as_ref()
                                    .map(|e| e.open_tab(&tab.url, false));
                                if let Some(id) = live_id {
                                    self.shared_tabs
                                        .borrow_mut()
                                        .set_live_owner(id, self.window_id);
                                    if let Some(home_url) = tab.pinned_home_url.as_deref() {
                                        self.push_pinned_tab_row(id, &tab.url, home_url);
                                    } else {
                                        self.push_tab_row(id, &tab.url);
                                    }
                                    if !tab.title.is_empty() {
                                        self.update_row(id, |entry| entry.title = tab.title.clone());
                                    }
                                    if meta_title.is_some() || meta_note.is_some() {
                                        self.with_active_list_mut(|list| {
                                            list.set_tab_meta(id, meta_title, meta_note);
                                        });
                                    }
                                    active_tab_id = Some(id);
                                }
                            }
                        } else {
                            let lazy_id = self.next_lazy_id();
                            if let Some(home_url) = tab.pinned_home_url.as_deref() {
                                self.push_lazy_pinned_tab_row(
                                    lazy_id, &tab.url, &tab.title, home_url,
                                );
                            } else {
                                self.push_lazy_tab_row(lazy_id, &tab.url, &tab.title);
                            }
                            if meta_title.is_some() || meta_note.is_some() {
                                self.with_active_list_mut(|list| {
                                    list.set_tab_meta(lazy_id, meta_title, meta_note);
                                });
                            }
                        }
                    }
                    self.rebuild_tabs_model();
                    if let Some(id) = active_tab_id {
                        self.select_tab(id);
                    }
                }
            }
            Some(WindowInitMode::NewTabs { urls }) => {
                let ws_id = self.active_workspace_id();
                self.ensure_workspace_loaded(&ws_id);
                self.rebuild_tabs_model();
                if urls.is_empty() {
                    self.new_tab();
                } else {
                    for (idx, url) in urls.iter().enumerate() {
                        self.open_tab(url, idx == 0);
                    }
                }
            }
            Some(WindowInitMode::RestoredView { active_tab }) => {
                let ws_id = self.active_workspace_id();
                self.ensure_workspace_loaded(&ws_id);
                self.rebuild_tabs_model();
                let target = self.with_active_list(|list| list.id_at(active_tab));
                if let Some(id) = target {
                    self.select_tab(id);
                } else {
                    self.activate_current_workspace_tab();
                }
            }
            Some(WindowInitMode::PullTab { tab_id }) => {
                let ws_id = self.active_workspace_id();
                self.ensure_workspace_loaded(&ws_id);
                self.rebuild_tabs_model();
                let exists = self.with_active_list(|list| list.get(tab_id).is_some());
                if exists {
                    self.select_tab(tab_id);
                } else {
                    self.activate_current_workspace_tab();
                }
            }
            None => {}
        }
        let ws_id = self.active_workspace_id();
        self.sync_workspaces_local();
        self.sync_peers_for_workspace(&ws_id);
        self.save_open_windows();
        trace_startup("first tab opened");
    }

    /// Writes the open-tabs session to the profile. Called periodically and
    /// on exit; history and bookmarks are saved the moment they change.

    // -- Engine events ------------------------------------------------------

    pub(super) fn handle_event(&self, event: BrowserEvent) {
        match event {
            BrowserEvent::Frame(image) => {
                if let Some(w) = self.webview() {
                    w.set_web_content(image);
                }
                self.host.request_redraw();
            }
            BrowserEvent::TabOpened { tab } => {
                // Opened by a page: its URL is not known yet, but it is not for typing into.
                self.shared_tabs
                    .borrow_mut()
                    .set_live_owner(tab, self.window_id);
                self.push_tab_row(tab, BLANK_URL);
                self.show_tab(tab, false);
                let ws_id = self.active_workspace_id();
                self.sync_workspaces();
                self.sync_peers_for_workspace(&ws_id);
                self.save_session();
            }
            BrowserEvent::TabClosed { tab } => self.close_tab(tab),
            BrowserEvent::Url { tab, url } => {
                // A different page has no use for the previous page's search results.
                let (navigated, url_changed, tab_ws_id) = {
                    let shared = self.shared_tabs.borrow();
                    shared
                        .find_tab(tab)
                        .map(|(ws_id, entry)| {
                            let is_active = self.is_active(tab);
                            let navigated = is_active
                                && input::without_fragment(&entry.url)
                                    != input::without_fragment(&url);
                            let changed = entry.url != url;
                            (navigated, changed, Some(ws_id.to_string()))
                        })
                        .unwrap_or((false, false, None))
                };
                if navigated {
                    self.close_find();
                }
                self.history.borrow_mut().record_visit(&url, unix_now());
                let is_web = input::is_web_url(&url);
                let url_for_iv = url.clone();
                self.update_row(tab, |entry| entry.url = url);
                if self.is_active(tab) {
                    if input::display_url(&url_for_iv).is_empty() {
                        if let Some(browser) = self.browser() {
                            browser.set_active_page("start".into());
                        }
                        self.populate_start_page();
                    } else if self.should_open_in_image_viewer(&url_for_iv) {
                        self.open_image_viewer(&url_for_iv);
                    } else if let Some(browser) = self.browser()
                        && matches!(browser.get_active_page().as_str(), "image" | "start")
                    {
                        browser.set_active_page(slint::SharedString::new());
                    }
                }
                if url_changed && is_web {
                    if let Some(ws_id) = tab_ws_id {
                        self.save_workspace_session(&ws_id);
                    } else {
                        self.save_session();
                    }
                }
            }
            BrowserEvent::Title { tab, title } => {
                let title = title.unwrap_or_default();
                let current_url = self
                    .shared_tabs
                    .borrow()
                    .find_tab(tab)
                    .map(|(_, entry)| entry.url.clone());
                if let Some(url) = current_url {
                    self.history.borrow_mut().set_title(&url, &title);
                }
                self.update_row(tab, |entry| entry.title = title);
            }
            BrowserEvent::InputMethod { tab, field } => {
                if self.is_active(tab) {
                    self.set_ime_field(field);
                }
            }
            BrowserEvent::Cursor { tab, cursor } => {
                if self.is_active(tab) {
                    if let Some(w) = self.webview() {
                        w.set_cursor(cursor.into());
                    }
                }
            }
            BrowserEvent::Favicon {
                tab,
                width,
                height,
                rgba,
            } => {
                self.handle_favicon(tab, width, height, rgba);
            }
            BrowserEvent::DownloadStarted {
                tab,
                id,
                url,
                filename,
                path,
                total_bytes,
            } => {
                self.handle_download_started(tab, id, url, filename, path, total_bytes);
            }
            BrowserEvent::DownloadProgress {
                tab,
                id,
                received_bytes,
                total_bytes,
            } => {
                self.handle_download_progress(tab, id, received_bytes, total_bytes);
            }
            BrowserEvent::DownloadFinished {
                tab,
                id,
                path,
                error,
            } => {
                self.handle_download_finished(tab, id, path, error);
            }
            BrowserEvent::DownloadCancelled { tab, id } => {
                self.handle_download_cancelled(tab, id);
            }
            BrowserEvent::MediaState {
                tab,
                playing,
                has_media,
                title,
            } => {
                self.handle_media_state(tab, playing, has_media, title);
            }
            BrowserEvent::Dialog { owner, dialog } => self.queue_dialog(owner, dialog),
            BrowserEvent::ContextMenu { tab, menu } => self.open_menu(tab, menu),
            BrowserEvent::SelectPopup { tab, select } => self.open_select(tab, select),
            BrowserEvent::FilePicker { tab, picker } => self.open_file_picker(tab, picker),
            BrowserEvent::ColorPicker { tab, picker } => self.open_color_picker(tab, picker),
            BrowserEvent::Tooltip { tab, text } => {
                if self.is_active(tab) {
                    self.show_tooltip(text);
                }
            }
            BrowserEvent::ControlHidden { id, .. } => self.control_hidden(id),
            BrowserEvent::Loading { tab, loading } => {
                self.update_row(tab, |entry| entry.loading = loading);
            }
            BrowserEvent::History {
                tab,
                can_go_back,
                can_go_forward,
            } => {
                self.update_row(tab, |entry| {
                    entry.can_go_back = can_go_back;
                    entry.can_go_forward = can_go_forward;
                });
            }
        }
    }

}
