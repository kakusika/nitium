//! Responders and builders for Nitium page controls (context menus, permission prompts,
//! HTTP authentication dialogs) backed by `welding` CEF producers.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use nitium_core::controls::{
    ControlId, DialogKind, DialogResponder, MenuEntry, MenuResponder, PageDialog, PageMenu, TabId,
};
use nitium_shell::BrowserEvent;
use welding::{AuthId, CefSurfaceProducer, ContextMenuTarget, PermissionId, PermissionKind};

use crate::browser::CefState;

// -- Context menu -------------------------------------------------------------

pub(crate) enum ContextAction {
    OpenLinkInNewTab(String),
    CopySelection,
    SelectAll,
    Back,
    Forward,
    Reload,
}

pub(crate) struct ContextMenuInfo {
    pub targets: Vec<ContextMenuTarget>,
    pub link_url: String,
    pub selection_text: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

pub(crate) fn build_context_menu(
    tab: TabId,
    control: ControlId,
    info: ContextMenuInfo,
    state: Weak<RefCell<CefState>>,
    on_event: Weak<dyn Fn(BrowserEvent)>,
) -> PageMenu {
    let mut entries = Vec::new();
    let mut actions: Vec<Option<ContextAction>> = Vec::new();

    if !info.link_url.is_empty() {
        entries.push(MenuEntry {
            label: "Open link in new tab".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(ContextAction::OpenLinkInNewTab(info.link_url)));
        entries.push(MenuEntry {
            label: String::new(),
            enabled: false,
            separator: true,
        });
        actions.push(None);
    }

    let editable = info.targets.contains(&ContextMenuTarget::Editable);
    if !info.selection_text.is_empty() || editable {
        entries.push(MenuEntry {
            label: "Copy".to_string(),
            enabled: !info.selection_text.is_empty(),
            separator: false,
        });
        actions.push(Some(ContextAction::CopySelection));
        entries.push(MenuEntry {
            label: "Select All".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(ContextAction::SelectAll));
        entries.push(MenuEntry {
            label: String::new(),
            enabled: false,
            separator: true,
        });
        actions.push(None);
    }

    entries.push(MenuEntry {
        label: "Back".to_string(),
        enabled: info.can_go_back,
        separator: false,
    });
    actions.push(Some(ContextAction::Back));

    entries.push(MenuEntry {
        label: "Forward".to_string(),
        enabled: info.can_go_forward,
        separator: false,
    });
    actions.push(Some(ContextAction::Forward));

    entries.push(MenuEntry {
        label: "Reload".to_string(),
        enabled: true,
        separator: false,
    });
    actions.push(Some(ContextAction::Reload));

    PageMenu::new(
        entries,
        control,
        Box::new(CefMenuResponder {
            tab,
            actions,
            state,
            on_event,
        }),
    )
}

struct CefMenuResponder {
    tab: TabId,
    actions: Vec<Option<ContextAction>>,
    state: Weak<RefCell<CefState>>,
    on_event: Weak<dyn Fn(BrowserEvent)>,
}

impl MenuResponder for CefMenuResponder {
    fn select(self: Box<Self>, index: usize) {
        let Some(Some(action)) = self.actions.into_iter().nth(index) else {
            return;
        };
        let Some(state_rc) = self.state.upgrade() else {
            return;
        };

        let events_to_emit = {
            let Ok(mut state) = state_rc.try_borrow_mut() else {
                return;
            };
            match action {
                ContextAction::OpenLinkInNewTab(url) => state.open_background_tab_for_page(&url),
                ContextAction::CopySelection => {
                    if let Some(tab) = state.tab_mut(self.tab) {
                        let _ = tab.producer.execute_script(
                            "document.execCommand('copy')",
                            "nitium://context-menu",
                        );
                    }
                    Vec::new()
                }
                ContextAction::SelectAll => {
                    if let Some(tab) = state.tab_mut(self.tab) {
                        let _ = tab.producer.execute_script(
                            "document.execCommand('selectAll')",
                            "nitium://context-menu",
                        );
                    }
                    Vec::new()
                }
                ContextAction::Back => {
                    if let Some(tab) = state.tab_mut(self.tab) {
                        let _ = tab.producer.go_back();
                    }
                    Vec::new()
                }
                ContextAction::Forward => {
                    if let Some(tab) = state.tab_mut(self.tab) {
                        let _ = tab.producer.go_forward();
                    }
                    Vec::new()
                }
                ContextAction::Reload => {
                    if let Some(tab) = state.tab_mut(self.tab) {
                        let _ = tab.producer.reload();
                    }
                    Vec::new()
                }
            }
        };

        if let Some(on_event) = self.on_event.upgrade() {
            for event in events_to_emit {
                (on_event)(event);
            }
        }
    }

    fn dismiss(self: Box<Self>) {}
}

// -- Permission dialog --------------------------------------------------------

pub(crate) fn build_permission_dialog(
    tab: TabId,
    id: PermissionId,
    origin: String,
    permissions: &[PermissionKind],
    state: Weak<RefCell<CefState>>,
) -> PageDialog {
    let names: Vec<&str> = permissions
        .iter()
        .map(|kind| match kind {
            PermissionKind::CameraStream => "camera",
            PermissionKind::MicStream => "microphone",
            PermissionKind::Geolocation => "location",
            PermissionKind::Notifications => "notifications",
            PermissionKind::Clipboard => "clipboard",
            PermissionKind::MidiSysex => "MIDI devices",
            PermissionKind::PointerLock => "pointer lock",
            PermissionKind::KeyboardLock => "keyboard lock",
            PermissionKind::LocalFonts => "local fonts",
            PermissionKind::StorageAccess => "storage access",
            PermissionKind::DesktopAudioCapture => "system audio capture",
            PermissionKind::DesktopVideoCapture => "screen capture",
            _ => "a browser feature",
        })
        .collect();
    let what = if names.is_empty() {
        "a browser feature".to_string()
    } else {
        names.join(", ")
    };
    let message = format!("Allow this site to access {what}?");

    PageDialog::new(
        DialogKind::Permission,
        origin,
        message,
        String::new(),
        None,
        Box::new(CefPermissionResponder {
            tab,
            id,
            state,
            answered: false,
        }),
    )
}

struct CefPermissionResponder {
    tab: TabId,
    id: PermissionId,
    state: Weak<RefCell<CefState>>,
    answered: bool,
}

impl CefPermissionResponder {
    fn respond(&mut self, allow: bool) {
        if self.answered {
            return;
        }
        self.answered = true;
        let Some(state_rc) = self.state.upgrade() else {
            return;
        };
        if let Ok(mut state) = state_rc.try_borrow_mut()
            && let Some(tab) = state.tab_mut(self.tab)
        {
            if allow {
                let _ = tab.producer.grant_permission(self.id);
            } else {
                let _ = tab.producer.deny_permission(self.id);
            }
        }
    }
}

impl DialogResponder for CefPermissionResponder {
    fn accept(mut self: Box<Self>, _text: &str, _password: &str) {
        self.respond(true);
    }

    fn cancel(mut self: Box<Self>) {
        self.respond(false);
    }
}

impl Drop for CefPermissionResponder {
    fn drop(&mut self) {
        self.respond(false);
    }
}

// -- HTTP authentication dialog -----------------------------------------------

pub(crate) fn build_auth_dialog(
    tab: TabId,
    id: AuthId,
    host: String,
    port: u16,
    realm: String,
    is_proxy: bool,
    state: Weak<RefCell<CefState>>,
) -> PageDialog {
    let origin = if port == 0 {
        host
    } else {
        format!("{host}:{port}")
    };
    let message = match (is_proxy, realm.is_empty()) {
        (true, true) => "Proxy requires authentication.".to_string(),
        (true, false) => format!("Proxy requires authentication ({realm})."),
        (false, true) => "Sign in to access this site.".to_string(),
        (false, false) => format!("Sign in ({realm})."),
    };

    PageDialog::new(
        DialogKind::Authentication,
        origin,
        message,
        String::new(),
        None,
        Box::new(CefAuthResponder {
            tab,
            id,
            state,
            answered: false,
        }),
    )
}

struct CefAuthResponder {
    tab: TabId,
    id: AuthId,
    state: Weak<RefCell<CefState>>,
    answered: bool,
}

impl CefAuthResponder {
    fn cancel_inner(&mut self) {
        if self.answered {
            return;
        }
        self.answered = true;
        let Some(state_rc) = self.state.upgrade() else {
            return;
        };
        if let Ok(mut state) = state_rc.try_borrow_mut()
            && let Some(tab) = state.tab_mut(self.tab)
        {
            let _ = tab.producer.cancel_auth(self.id);
        }
    }
}

impl DialogResponder for CefAuthResponder {
    fn accept(mut self: Box<Self>, text: &str, password: &str) {
        if self.answered {
            return;
        }
        self.answered = true;
        let Some(state_rc) = self.state.upgrade() else {
            return;
        };
        if let Ok(mut state) = state_rc.try_borrow_mut()
            && let Some(tab) = state.tab_mut(self.tab)
        {
            let _ = tab.producer.answer_auth(self.id, text, password);
        }
    }

    fn cancel(mut self: Box<Self>) {
        self.cancel_inner();
    }
}

impl Drop for CefAuthResponder {
    fn drop(&mut self) {
        self.cancel_inner();
    }
}

// Keep `Rc` import used if needed by future helpers.
#[allow(dead_code)]
fn _assert_rc(_: &Rc<RefCell<CefState>>) {}
