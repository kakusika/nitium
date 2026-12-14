//! Page controls: JavaScript/permission dialogs, file & color pickers, tooltips, and popup menus.

use std::path::PathBuf;
use std::time::Duration;

use nitium_webview::controls::{
    ControlId, DialogKind, PageColorPicker, PageDialog, PageFilePicker, PageMenu, PageSelect, Rgb,
    TabId,
};
use slint::{Model, SharedString};

use nitium_webview::DialogOwner;

use crate::MenuRow;

use super::BrowserApp;

/// The popup menu currently shown, with what is needed to answer it.
pub(super) enum Popup {
    Menu(PageMenu),
    Select {
        select: PageSelect,
        /// Identifiers of the options chosen so far (a multi-select is applied on close).
        chosen: Vec<usize>,
    },
}

impl Popup {
    pub(super) fn control_id(&self) -> ControlId {
        match self {
            Popup::Menu(menu) => menu.control_id(),
            Popup::Select { select, .. } => select.control_id(),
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
        self.tab_list.borrow().active_id()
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
            .is_some_and(|popup| popup.control_id() == id);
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
        let rows: Vec<MenuRow> = menu
            .entries()
            .iter()
            .map(|entry| MenuRow {
                label: entry.label.as_str().into(),
                enabled: entry.enabled,
                separator: entry.separator,
                checked: false,
                heading: false,
                indented: false,
            })
            .collect();
        // A context menu opens where the user clicked.
        let (x, y) = self.last_pointer.get();
        let scale = self.scale_factor();
        self.show_popup(rows, x / scale, y / scale, 0.0, Popup::Menu(menu));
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
            Popup::Select { select, chosen },
        );
    }

    pub(super) fn show_popup(&self, rows: Vec<MenuRow>, x: f32, y: f32, min_width: f32, popup: Popup) {
        self.dismiss_popup();
        let Some(browser) = self.controls() else {
            return;
        };
        // Rows are 28px (9px for separators) plus 4px padding above and below.
        let height: f32 = 8.0
            + rows
                .iter()
                .map(|row| if row.separator { 9.0 } else { 28.0 })
                .sum::<f32>();
        self.menu_rows.set_vec(rows);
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

    pub(super) fn focus_page(&self) {
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }

}
