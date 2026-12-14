//! Page controls: JavaScript/permission dialogs, file & color pickers, tooltips, and popup menus.

use std::path::PathBuf;
use std::time::Duration;

use nitium_core::input;
use nitium_core::menus::{MenuCommand, MenuContext, MenuEntrySpec};
use nitium_webview::controls::{
    ControlId, DialogKind, PageColorPicker, PageDialog, PageFilePicker, PageMenu, PageMenuAction,
    PageMenuContext, PageSelect, Rgb, TabId,
};
use slint::{Model, SharedString};

use nitium_webview::DialogOwner;

use crate::MenuRow;

use super::BrowserApp;

/// Actions selectable from the hamburger application menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppMenuAction {
    NewTab,
    NewWindow,
    ToggleSidePane,
    ToggleBookmarkBar,
    Bookmarks,
    History,
    Downloads,
    Notes,
    LivePages,
    Schedule,
    Settings,
    Quit,
}

/// The popup menu currently shown, with what is needed to answer it.
pub(super) enum Popup {
    /// Legacy/Servo menu backed by engine-provided entry indices.
    Menu(PageMenu),
    /// Shell-built customizable page context menu (CEF and context-reporting engines).
    CustomPageMenu {
        menu: PageMenu,
        commands: Vec<Option<MenuCommand>>,
        context: PageMenuContext,
        page_url: String,
    },
    /// Shell-built customizable tab context menu.
    TabMenu {
        tab: TabId,
        commands: Vec<Option<MenuCommand>>,
    },
    /// Bookmark bar folder dropdown / popout menu.
    BookmarkBarFolder {
        urls: Vec<Option<String>>,
    },
    /// Bookmark bar quick source switcher menu.
    BookmarkBarSource {
        source_ids: Vec<String>,
    },
    /// Application hamburger menu (New tab, New window, pages, Quit).
    AppMenu {
        actions: Vec<Option<AppMenuAction>>,
    },
    Select {
        select: PageSelect,
        /// Identifiers of the options chosen so far (a multi-select is applied on close).
        chosen: Vec<usize>,
    },
}

impl Popup {
    pub(super) fn control_id(&self) -> Option<ControlId> {
        match self {
            Popup::Menu(menu) | Popup::CustomPageMenu { menu, .. } => Some(menu.control_id()),
            Popup::TabMenu { .. }
            | Popup::BookmarkBarFolder { .. }
            | Popup::BookmarkBarSource { .. }
            | Popup::AppMenu { .. } => None,
            Popup::Select { select, .. } => Some(select.control_id()),
        }
    }
}

fn slint_color(rgb: Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(rgb.red, rgb.green, rgb.blue)
}

fn rgb_of(color: slint::Color) -> Rgb {
    Rgb {
        red: color.red(),
        green: color.green(),
        blue: color.blue(),
    }
}

impl BrowserApp {
    // -- Questions from the page ------------------------------------------------------

    pub(super) fn active_tab_id(&self) -> Option<TabId> {
        self.active_tab_id.get()
    }

    pub(super) fn queue_dialog(&self, owner: DialogOwner, dialog: PageDialog) {
        self.dialogs.borrow_mut().push((owner, dialog));
        let showing = self.controls().map_or(false, |b| b.get_dialog_visible());
        if !showing {
            self.refresh_dialog();
        }
    }

    /// Shows the oldest question asked by the browser or the active tab, or hides the
    /// dialog if there is none.
    pub(super) fn refresh_dialog(&self) {
        let Some(browser) = self.controls() else {
            return;
        };
        let active = self.active_tab_id();
        // (kind, title, message, initial text)
        let front = self
            .dialogs
            .borrow()
            .iter()
            .find(|(owner, _)| owner.is_shown_with(active))
            .map(|(_, dialog)| {
                let (kind, title) = match dialog.kind() {
                    DialogKind::Alert => (0, format!("{} says", dialog.origin())),
                    DialogKind::Confirm => (1, format!("{} says", dialog.origin())),
                    DialogKind::Prompt => (2, format!("{} says", dialog.origin())),
                    DialogKind::Permission => (3, "Permission request".to_string()),
                    DialogKind::Authentication => (4, "Sign in".to_string()),
                };
                (
                    kind,
                    title,
                    dialog.message().to_string(),
                    dialog.default_text().to_string(),
                )
            });
        let Some((kind, title, message, initial)) = front else {
            browser.set_dialog_visible(false);
            return;
        };
        browser.set_dialog_kind(kind);
        browser.set_dialog_title(title.into());
        browser.set_dialog_message(message.into());
        browser.set_dialog_input(initial.into());
        browser.set_dialog_password(SharedString::new());
        browser.set_dialog_visible(true);
        // Opened once the current event is done: answering the previous question closes
        // the dialog after this runs, and the next one must open after that.
        let weak_controls = self.controls.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(controls) = weak_controls.upgrade() {
                controls.invoke_show_dialog();
            }
        });
    }

    /// OK / Allow / Sign in (`accept`) or Cancel / Deny for the dialog on screen.
    pub(super) fn answer_dialog(&self, accept: bool) {
        let Some(browser) = self.controls() else {
            return;
        };
        let active = self.active_tab_id();
        let dialog = {
            let mut dialogs = self.dialogs.borrow_mut();
            let position = dialogs.iter().position(|(owner, _)| owner.is_shown_with(active));
            position.map(|position| dialogs.remove(position).1)
        };
        let Some(dialog) = dialog else {
            browser.set_dialog_visible(false);
            return;
        };
        let input = browser.get_dialog_input();
        let password = browser.get_dialog_password();
        // Answered with no borrow held: the engine may react by raising new events.
        if accept {
            dialog.accept(input.as_str(), password.as_str());
        } else {
            dialog.cancel();
        }
        browser.set_dialog_password(SharedString::new());
        self.refresh_dialog();
        if !browser.get_dialog_visible() {
            self.focus_page();
        }
    }

    /// The engine withdrew a control: forget it if it is still on screen.
    pub(super) fn control_hidden(&self, id: ControlId) {
        // The host's file dialog may still be open; its answer will find nothing to answer.
        self.file_pickers.borrow_mut().retain(|(_, picker)| picker.control_id() != id);
        let color_withdrawn = self
            .color_picker
            .borrow()
            .as_ref()
            .is_some_and(|(_, picker)| picker.control_id() == id);
        if color_withdrawn {
            self.answer_color_picker(None);
        }
        let removed = {
            let mut dialogs = self.dialogs.borrow_mut();
            let before = dialogs.len();
            dialogs.retain(|(_, dialog)| dialog.control_id() != Some(id));
            dialogs.len() != before
        };
        if removed {
            self.refresh_dialog();
        }
        let popup_withdrawn = self
            .popup
            .borrow()
            .as_ref()
            .is_some_and(|popup| popup.control_id() == Some(id));
        if popup_withdrawn {
            self.dismiss_popup();
        }
    }

    // -- File and colour pickers, tooltips -------------------------------------------------

    pub(super) fn open_file_picker(&self, tab: TabId, picker: PageFilePicker) {
        let id = picker.control_id();
        let request = picker.request().clone();
        self.file_pickers.borrow_mut().push((tab, picker));
        let weak = self.weak_self.clone();
        (self.host.pick_files)(
            request,
            Box::new(move |paths| {
                if let Some(this) = weak.upgrade() {
                    this.answer_file_picker(id, paths);
                }
            }),
        );
    }

    /// The host's file dialog closed. The page may have withdrawn the request meanwhile.
    pub(super) fn answer_file_picker(&self, id: ControlId, paths: Vec<PathBuf>) {
        let picker = {
            let mut pickers = self.file_pickers.borrow_mut();
            let position = pickers.iter().position(|(_, picker)| picker.control_id() == id);
            position.map(|position| pickers.remove(position).1)
        };
        if let Some(picker) = picker {
            picker.choose(paths);
        }
    }

    pub(super) fn open_color_picker(&self, tab: TabId, picker: PageColorPicker) {
        let Some(browser) = self.controls() else {
            return;
        };
        let start = picker.current().unwrap_or(Rgb {
            red: 0,
            green: 0,
            blue: 0,
        });
        // A newer request replaces an older one, which keeps its color.
        let older = self.color_picker.borrow_mut().replace((tab, picker));
        drop(older);
        self.color_hex_typed.set(false);
        browser.set_color_picker_color(slint_color(start));
        browser.set_color_picker_hex(start.to_hex().into());
        browser.set_color_picker_visible(true);
        // Opened once the current event is done, like the page dialog.
        let weak_controls = self.controls.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(controls) = weak_controls.upgrade() {
                controls.invoke_show_color_picker();
            }
        });
    }

    /// OK (`Some`) or Cancel (`None`) in the color picker, or the request went away.
    pub(super) fn answer_color_picker(&self, color: Option<slint::Color>) {
        let picker = self.color_picker.borrow_mut().take();
        if let Some(browser) = self.controls() {
            browser.set_color_picker_visible(false);
        }
        let Some((_, picker)) = picker else {
            return;
        };
        match color {
            Some(color) => picker.choose(rgb_of(color)),
            None => picker.dismiss(),
        }
    }

    pub(super) fn color_picker_color_changed(&self, color: slint::Color) {
        // A color typed into the hex field is not written back over the typing.
        if self.color_hex_typed.replace(false) {
            return;
        }
        if let Some(browser) = self.controls() {
            browser.set_color_picker_hex(rgb_of(color).to_hex().into());
        }
    }

    pub(super) fn color_picker_hex_edited(&self, text: &str) {
        let (Some(rgb), Some(browser)) = (Rgb::from_hex(text), self.controls()) else {
            return;
        };
        let color = slint_color(rgb);
        if browser.get_color_picker_color() != color {
            self.color_hex_typed.set(true);
            browser.set_color_picker_color(color);
        }
    }

    /// Shows `text` at the pointer, or hides the tooltip.
    pub(super) fn show_tooltip(&self, text: Option<String>) {
        let Some(browser) = self.controls() else {
            return;
        };
        match text {
            Some(text) => {
                let (x, y) = self.last_pointer.get();
                let scale = self.scale_factor();
                browser.set_tooltip_x(x / scale);
                browser.set_tooltip_y(y / scale);
                browser.set_tooltip_text(text.into());
            }
            None => browser.set_tooltip_text(SharedString::new()),
        }
    }

    // -- Popup menus (context menu, <select>) -------------------------------------------

    pub(super) fn open_menu(&self, tab: TabId, menu: PageMenu) {
        if !self.is_active(tab) {
            return;
        }
        // A context menu opens where the user clicked.
        let (x, y) = self.last_pointer.get();
        let scale = self.scale_factor();

        if let Some(ctx) = menu.context().cloned() {
            let page_url = self
                .active_tab_entry()
                .map(|e| e.url)
                .unwrap_or_default();
            let mut active_contexts = Vec::new();
            if !ctx.media_url.is_empty() {
                active_contexts.push(MenuContext::Image);
            }
            if !ctx.link_url.is_empty() {
                active_contexts.push(MenuContext::Link);
            }
            if !ctx.selection_text.trim().is_empty() {
                active_contexts.push(MenuContext::Selection);
            }
            if ctx.editable {
                active_contexts.push(MenuContext::Editable);
            }
            active_contexts.push(MenuContext::Page);

            let specs = self.menu_config.borrow().compose(&active_contexts);
            let mut rows = Vec::with_capacity(specs.len());
            let mut commands = Vec::with_capacity(specs.len());
            let is_web_page = input::is_web_url(&page_url);
            let is_bookmarked = is_web_page && self.bookmarks.borrow().contains(&page_url);

            for spec in specs {
                match spec {
                    MenuEntrySpec::Separator => {
                        rows.push(MenuRow {
                            label: SharedString::new(),
                            icon: SharedString::new(),
                            enabled: false,
                            separator: true,
                            checked: false,
                            heading: false,
                            indented: false,
                        });
                        commands.push(None);
                    }
                    MenuEntrySpec::Command(cmd) => {
                        let (label, icon, enabled) =
                            resolve_page_command_row(cmd, &ctx, is_web_page, is_bookmarked);
                        rows.push(MenuRow {
                            label: label.into(),
                            icon: icon.into(),
                            enabled,
                            separator: false,
                            checked: false,
                            heading: false,
                            indented: false,
                        });
                        commands.push(Some(cmd));
                    }
                }
            }
            if rows.is_empty() {
                menu.dismiss();
                return;
            }
            self.show_popup(
                rows,
                x / scale,
                y / scale,
                216.0,
                false,
                Popup::CustomPageMenu {
                    menu,
                    commands,
                    context: ctx,
                    page_url,
                },
            );
            return;
        }

        // Fallback for engines that provide pre-built menu entries without PageMenuContext.
        let rows: Vec<MenuRow> = menu
            .entries()
            .iter()
            .map(|entry| MenuRow {
                label: entry.label.as_str().into(),
                icon: SharedString::new(),
                enabled: entry.enabled,
                separator: entry.separator,
                checked: false,
                heading: false,
                indented: false,
            })
            .collect();
        self.show_popup(rows, x / scale, y / scale, 180.0, false, Popup::Menu(menu));
    }

    /// Opens the customizable tab context menu at window coordinates `(x, y)`.
    pub(super) fn open_tab_context_menu(&self, tab: TabId, x: f32, y: f32) {
        let Some(entry) = self.with_active_list(|list| list.get(tab).cloned()) else {
            return;
        };
        let tab_count = self.with_active_list(|list| list.len());
        let specs = self.menu_config.borrow().items(MenuContext::Tab).to_vec();
        let can_pin =
            entry.is_pinned() || (!entry.url.is_empty() && entry.url != input::BLANK_URL);
        let can_copy_url = !input::display_url(&entry.url).is_empty();
        let can_close_others = tab_count > 1;

        let mut rows = Vec::with_capacity(specs.len());
        let mut commands = Vec::with_capacity(specs.len());

        for spec in specs {
            match spec {
                MenuEntrySpec::Separator => {
                    rows.push(MenuRow {
                        label: SharedString::new(),
                        icon: SharedString::new(),
                        enabled: false,
                        separator: true,
                        checked: false,
                        heading: false,
                        indented: false,
                    });
                    commands.push(None);
                }
                MenuEntrySpec::Command(cmd) => {
                    let (label, icon, enabled) = match cmd {
                        MenuCommand::TabPin => (
                            if entry.is_pinned() {
                                "Unpin tab"
                            } else {
                                "Pin tab"
                            },
                            if entry.is_pinned() {
                                "pinned-off"
                            } else {
                                "pin"
                            },
                            can_pin,
                        ),
                        MenuCommand::TabClose => (
                            if entry.is_pinned() {
                                "Reset to pinned URL"
                            } else {
                                "Close tab"
                            },
                            if entry.is_pinned() { "refresh" } else { "x" },
                            true,
                        ),
                        MenuCommand::TabCloseOthers => {
                            (cmd.default_label(), cmd.icon(), can_close_others)
                        }
                        MenuCommand::TabCopyUrl => {
                            (cmd.default_label(), cmd.icon(), can_copy_url)
                        }
                        _ => (cmd.default_label(), cmd.icon(), true),
                    };
                    rows.push(MenuRow {
                        label: label.into(),
                        icon: icon.into(),
                        enabled,
                        separator: false,
                        checked: false,
                        heading: false,
                        indented: false,
                    });
                    commands.push(Some(cmd));
                }
            }
        }

        if rows.is_empty() {
            return;
        }
        self.show_popup(
            rows,
            x,
            y,
            216.0,
            true,
            Popup::TabMenu { tab, commands },
        );
    }

    pub(super) fn open_select(&self, tab: TabId, select: PageSelect) {
        if !self.is_active(tab) {
            return;
        }
        let rows: Vec<MenuRow> = select
            .choices()
            .iter()
            .map(|choice| MenuRow {
                label: choice.label.as_str().into(),
                icon: SharedString::new(),
                enabled: choice.selectable,
                separator: false,
                checked: choice.selected,
                heading: choice.heading,
                indented: choice.indented,
            })
            .collect();
        let chosen = select
            .choices()
            .iter()
            .filter(|choice| choice.selected && !choice.heading)
            .map(|choice| choice.id)
            .collect();
        // A list drops down from the bottom edge of its element, as wide as the element.
        let area = select.area();
        let scale = self.scale_factor();
        self.show_popup(
            rows,
            area.x / scale,
            (area.y + area.height) / scale,
            area.width / scale,
            false,
            Popup::Select { select, chosen },
        );
    }

    pub(super) fn show_popup(
        &self,
        rows: Vec<MenuRow>,
        x: f32,
        y: f32,
        min_width: f32,
        window_coords: bool,
        popup: Popup,
    ) {
        self.dismiss_popup();
        let Some(browser) = self.controls() else {
            return;
        };
        // Rows are 30px (11px for separators) plus 4px padding above and below.
        let height: f32 = 8.0
            + rows
                .iter()
                .map(|row| if row.separator { 11.0 } else { 30.0 })
                .sum::<f32>();
        self.menu_rows.set_vec(rows);
        browser.set_menu_window_coords(window_coords);
        browser.set_menu_x(x);
        browser.set_menu_y(y);
        browser.set_menu_width(min_width);
        browser.set_menu_height(height);
        browser.set_menu_visible(true);
        *self.popup.borrow_mut() = Some(popup);
    }

    pub(super) fn menu_activate(&self, index: usize) {
        // Taken out of the cell first: answering may make the engine raise new events.
        let popup = self.popup.borrow_mut().take();
        match popup {
            None => {}
            Some(Popup::Menu(menu)) => {
                self.hide_popup();
                menu.select(index);
                self.focus_page();
            }
            Some(Popup::CustomPageMenu {
                menu,
                commands,
                context,
                page_url,
            }) => {
                self.hide_popup();
                let cmd = commands.get(index).copied().flatten();
                match cmd {
                    Some(MenuCommand::OpenLinkNewTab) if !context.link_url.is_empty() => {
                        menu.dismiss();
                        self.open_tab(&context.link_url, true);
                    }
                    Some(MenuCommand::OpenLinkNewWindow) if !context.link_url.is_empty() => {
                        menu.dismiss();
                        self.host.open_new_window(vec![context.link_url]);
                    }
                    Some(MenuCommand::CopyLink) if !context.link_url.is_empty() => {
                        menu.dismiss();
                        self.host.copy_text(&context.link_url);
                    }
                    Some(MenuCommand::DownloadImage) if !context.media_url.is_empty() => {
                        menu.perform_action(PageMenuAction::DownloadUrl(context.media_url));
                    }
                    Some(MenuCommand::OpenImageNewTab) if !context.media_url.is_empty() => {
                        menu.dismiss();
                        self.open_tab(&context.media_url, true);
                    }
                    Some(MenuCommand::OpenImageNewWindow) if !context.media_url.is_empty() => {
                        menu.dismiss();
                        self.host.open_new_window(vec![context.media_url]);
                    }
                    Some(MenuCommand::CopyImageAddress) if !context.media_url.is_empty() => {
                        menu.dismiss();
                        self.host.copy_text(&context.media_url);
                    }
                    Some(MenuCommand::SearchSelection)
                        if !context.selection_text.trim().is_empty() =>
                    {
                        menu.dismiss();
                        let search_url = input::resolve(
                            context.selection_text.trim(),
                            &self.settings.borrow().search_url,
                        );
                        self.open_tab(&search_url, true);
                    }
                    Some(MenuCommand::Cut) => menu.perform_action(PageMenuAction::Cut),
                    Some(MenuCommand::Copy) => menu.perform_action(PageMenuAction::Copy),
                    Some(MenuCommand::Paste) => menu.perform_action(PageMenuAction::Paste),
                    Some(MenuCommand::SelectAll) => menu.perform_action(PageMenuAction::SelectAll),
                    Some(MenuCommand::Back) => menu.perform_action(PageMenuAction::Back),
                    Some(MenuCommand::Forward) => menu.perform_action(PageMenuAction::Forward),
                    Some(MenuCommand::Reload) => menu.perform_action(PageMenuAction::Reload),
                    Some(MenuCommand::BookmarkPage) => {
                        menu.dismiss();
                        self.open_bookmark_popover();
                    }
                    Some(MenuCommand::CopyPageUrl) if !page_url.is_empty() => {
                        menu.dismiss();
                        self.host.copy_text(&page_url);
                    }
                    Some(MenuCommand::NewWindow) => {
                        menu.dismiss();
                        self.host.open_new_window(Vec::new());
                    }
                    _ => {
                        menu.dismiss();
                    }
                }
                self.focus_page();
            }
            Some(Popup::TabMenu { tab, commands }) => {
                self.hide_popup();
                let cmd = commands.get(index).copied().flatten();
                match cmd {
                    Some(MenuCommand::TabEdit) => {
                        if let Some(controls) = self.controls() {
                            controls.set_tab_edit_seq(controls.get_tab_edit_seq().wrapping_add(1));
                        }
                    }
                    Some(MenuCommand::TabPin) => self.toggle_pin_tab(tab),
                    Some(MenuCommand::TabReload) => self.reload_tab(tab),
                    Some(MenuCommand::TabDuplicate) => self.duplicate_tab(tab),
                    Some(MenuCommand::TabOpenNewWindow) => {
                        let ws_id = self.active_workspace_id();
                        self.host.open_new_window_with_tab(ws_id, tab);
                    }
                    Some(MenuCommand::TabCopyUrl) => {
                        if let Some(url) = self.with_active_list(|list| {
                            list.get(tab).map(|entry| entry.url.clone())
                        }) {
                            let display = input::display_url(&url);
                            if !display.is_empty() {
                                self.host.copy_text(display);
                            }
                        }
                    }
                    Some(MenuCommand::TabClose) => self.close_tab(tab),
                    Some(MenuCommand::TabCloseOthers) => self.close_other_tabs(tab),
                    _ => {}
                }
            }
            Some(Popup::BookmarkBarFolder { urls }) => {
                self.hide_popup();
                if let Some(Some(url)) = urls.get(index) {
                    self.open_bookmark_bar_item(url, true);
                }
            }
            Some(Popup::BookmarkBarSource { source_ids }) => {
                self.hide_popup();
                if let Some(id) = source_ids.get(index) {
                    self.set_bookmark_bar_source(id);
                }
            }
            Some(Popup::AppMenu { actions }) => {
                self.hide_popup();
                match actions.get(index).copied().flatten() {
                    Some(AppMenuAction::NewTab) => self.new_tab(),
                    Some(AppMenuAction::NewWindow) => self.host.open_new_window(Vec::new()),
                    Some(AppMenuAction::ToggleSidePane) => self.toggle_sidebar(),
                    Some(AppMenuAction::ToggleBookmarkBar) => self.toggle_bookmark_bar(),
                    Some(AppMenuAction::Bookmarks) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Bookmarks);
                    }
                    Some(AppMenuAction::History) => {
                        self.open_internal_page(nitium_core::input::InternalPage::History);
                    }
                    Some(AppMenuAction::Downloads) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Downloads);
                    }
                    Some(AppMenuAction::Notes) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Notes);
                    }
                    Some(AppMenuAction::LivePages) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Live);
                    }
                    Some(AppMenuAction::Schedule) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Schedule);
                    }
                    Some(AppMenuAction::Settings) => {
                        self.open_internal_page(nitium_core::input::InternalPage::Settings);
                    }
                    Some(AppMenuAction::Quit) => self.quit_app(),
                    None => {}
                }
            }
            Some(Popup::Select { select, mut chosen }) => {
                let choice = select.choices().get(index).cloned();
                match choice {
                    Some(choice) if choice.selectable && !choice.heading => {
                        if select.multiple() {
                            // Stay open: toggle this option and wait for the user to finish.
                            match chosen.iter().position(|&id| id == choice.id) {
                                Some(position) => {
                                    chosen.remove(position);
                                }
                                None => chosen.push(choice.id),
                            }
                            if let Some(mut row) = self.menu_rows.row_data(index) {
                                row.checked = chosen.contains(&choice.id);
                                self.menu_rows.set_row_data(index, row);
                            }
                            *self.popup.borrow_mut() = Some(Popup::Select { select, chosen });
                        } else {
                            self.hide_popup();
                            select.submit(vec![choice.id]);
                            self.focus_page();
                        }
                    }
                    // A heading or a disabled option: nothing happens, the list stays.
                    _ => *self.popup.borrow_mut() = Some(Popup::Select { select, chosen }),
                }
            }
        }
    }

    /// A click outside the menu: closes it. A multi-select applies what was ticked.
    pub(super) fn menu_dismiss(&self) {
        let popup = self.popup.borrow_mut().take();
        self.hide_popup();
        if let Some(Popup::Select { select, chosen }) = popup {
            if select.multiple() {
                select.submit(chosen);
            }
        }
        self.focus_page();
    }

    /// Closes the popup without answering it (the engine treats that as "no change").
    pub(super) fn dismiss_popup(&self) {
        let popup = self.popup.borrow_mut().take();
        if popup.is_some() {
            self.hide_popup();
        }
    }

    pub(super) fn hide_popup(&self) {
        if let Some(browser) = self.controls() {
            browser.set_menu_visible(false);
        }
    }

    /// Opens the main application hamburger menu at window coordinates `(x, y)`.
    pub(super) fn open_app_menu(&self, x: f32, y: f32) {
        let side_pane_open = self.browser().is_some_and(|b| b.get_sidebar_open());
        let bookmark_bar_visible = self.settings.borrow().bookmark_bar_visible;

        let mut rows = Vec::new();
        let mut actions = Vec::new();

        let push_item = |rows: &mut Vec<MenuRow>,
                         actions: &mut Vec<Option<AppMenuAction>>,
                         label: &str,
                         icon: &str,
                         action: AppMenuAction| {
            rows.push(MenuRow {
                label: label.into(),
                icon: icon.into(),
                enabled: true,
                separator: false,
                checked: false,
                heading: false,
                indented: false,
            });
            actions.push(Some(action));
        };
        let push_sep = |rows: &mut Vec<MenuRow>, actions: &mut Vec<Option<AppMenuAction>>| {
            rows.push(MenuRow {
                label: SharedString::new(),
                icon: SharedString::new(),
                enabled: false,
                separator: true,
                checked: false,
                heading: false,
                indented: false,
            });
            actions.push(None);
        };

        push_item(&mut rows, &mut actions, "New tab", "plus", AppMenuAction::NewTab);
        push_item(
            &mut rows,
            &mut actions,
            "New window",
            "app-window",
            AppMenuAction::NewWindow,
        );
        push_sep(&mut rows, &mut actions);
        push_item(
            &mut rows,
            &mut actions,
            if side_pane_open {
                "Hide side pane"
            } else {
                "Show side pane"
            },
            "sidebar",
            AppMenuAction::ToggleSidePane,
        );
        push_item(
            &mut rows,
            &mut actions,
            if bookmark_bar_visible {
                "Hide bookmark bar"
            } else {
                "Show bookmark bar"
            },
            "bookmark",
            AppMenuAction::ToggleBookmarkBar,
        );
        push_sep(&mut rows, &mut actions);
        push_item(
            &mut rows,
            &mut actions,
            "Bookmarks",
            "bookmark",
            AppMenuAction::Bookmarks,
        );
        push_item(
            &mut rows,
            &mut actions,
            "History",
            "history",
            AppMenuAction::History,
        );
        push_item(
            &mut rows,
            &mut actions,
            "Downloads",
            "download",
            AppMenuAction::Downloads,
        );
        push_item(&mut rows, &mut actions, "Notes", "pencil", AppMenuAction::Notes);
        push_item(
            &mut rows,
            &mut actions,
            "Live Pages",
            "activity",
            AppMenuAction::LivePages,
        );
        push_item(
            &mut rows,
            &mut actions,
            "Schedule",
            "alarm",
            AppMenuAction::Schedule,
        );
        push_item(
            &mut rows,
            &mut actions,
            "Settings",
            "settings",
            AppMenuAction::Settings,
        );
        push_sep(&mut rows, &mut actions);
        push_item(&mut rows, &mut actions, "Quit Nitium", "x", AppMenuAction::Quit);

        self.show_popup(rows, x, y, 220.0, true, Popup::AppMenu { actions });
    }

    /// Saves all open window and workspace sessions and exits the application cleanly.
    pub(super) fn quit_app(&self) {
        self.save_open_windows();
        let active_ws = self.active_workspace_id();
        self.save_workspace_session(&active_ws);
        self.for_each_peer(|peer| {
            let ws = peer.active_workspace_id();
            peer.save_workspace_session(&ws);
        });
        let _ = slint::quit_event_loop();
    }

    pub(super) fn focus_page(&self) {
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }
}

fn resolve_page_command_row(
    cmd: MenuCommand,
    ctx: &PageMenuContext,
    is_web_page: bool,
    is_bookmarked: bool,
) -> (String, &'static str, bool) {
    match cmd {
        MenuCommand::SearchSelection => {
            let trimmed = ctx.selection_text.trim();
            let preview: String = trimmed.chars().take(20).collect();
            let suffix = if trimmed.chars().count() > 20 { "…" } else { "" };
            let label = if preview.is_empty() {
                cmd.default_label().to_string()
            } else {
                format!("Search \"{preview}{suffix}\"")
            };
            (label, cmd.icon(), !trimmed.is_empty())
        }
        MenuCommand::Cut => (
            cmd.default_label().to_string(),
            cmd.icon(),
            ctx.editable && !ctx.selection_text.is_empty(),
        ),
        MenuCommand::Copy => (
            cmd.default_label().to_string(),
            cmd.icon(),
            !ctx.selection_text.is_empty(),
        ),
        MenuCommand::Paste => (cmd.default_label().to_string(), cmd.icon(), ctx.editable),
        MenuCommand::Back => (cmd.default_label().to_string(), cmd.icon(), ctx.can_go_back),
        MenuCommand::Forward => (
            cmd.default_label().to_string(),
            cmd.icon(),
            ctx.can_go_forward,
        ),
        MenuCommand::BookmarkPage => (
            if is_bookmarked {
                "Edit bookmark".to_string()
            } else {
                cmd.default_label().to_string()
            },
            cmd.icon(),
            is_web_page,
        ),
        MenuCommand::CopyPageUrl => (cmd.default_label().to_string(), cmd.icon(), is_web_page),
        MenuCommand::OpenLinkNewTab | MenuCommand::OpenLinkNewWindow | MenuCommand::CopyLink => (
            cmd.default_label().to_string(),
            cmd.icon(),
            !ctx.link_url.is_empty(),
        ),
        MenuCommand::DownloadImage
        | MenuCommand::OpenImageNewTab
        | MenuCommand::OpenImageNewWindow
        | MenuCommand::CopyImageAddress => (
            cmd.default_label().to_string(),
            cmd.icon(),
            !ctx.media_url.is_empty(),
        ),
        _ => (cmd.default_label().to_string(), cmd.icon(), true),
    }
}
