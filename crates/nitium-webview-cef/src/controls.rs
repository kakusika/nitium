//! Unified page-control responders (context menu, permission prompts, HTTP auth) shared
//! by both out-of-process (Linux) and in-process (Windows/macOS) CEF backends.

use std::rc::Rc;

use nitium_webview::controls::{
    ControlId, DialogKind, DialogResponder, MenuEntry, MenuResponder, PageDialog, PageMenu,
    PageMenuAction, PageMenuContext, TabId,
};

use crate::clipboard::SharedClipboard;
use crate::ipc::{HostCommand, IpcContextAction};

pub(crate) type CommandSender = Rc<dyn Fn(HostCommand)>;

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_context_menu(
    window: u32,
    tab: TabId,
    control: ControlId,
    editable: bool,
    link_url: String,
    media_url: String,
    selection_text: String,
    can_go_back: bool,
    can_go_forward: bool,
    send_cmd: CommandSender,
    clipboard: SharedClipboard,
) -> PageMenu {
    let context = PageMenuContext {
        editable,
        link_url: link_url.clone(),
        media_url: media_url.clone(),
        selection_text: selection_text.clone(),
        can_go_back,
        can_go_forward,
    };

    let mut entries = Vec::new();
    let mut actions: Vec<Option<IpcContextAction>> = Vec::new();

    if !media_url.is_empty() {
        entries.push(MenuEntry {
            label: "Download image".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::DownloadUrl(media_url.clone())));
        entries.push(MenuEntry {
            label: "Open image in new tab".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::OpenLinkInNewTab(media_url.clone())));
        entries.push(MenuEntry {
            label: "Copy image address".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::CopyLink(media_url)));
        entries.push(MenuEntry {
            label: String::new(),
            enabled: false,
            separator: true,
        });
        actions.push(None);
    }

    if !link_url.is_empty() {
        entries.push(MenuEntry {
            label: "Open link in new tab".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::OpenLinkInNewTab(link_url.clone())));
        entries.push(MenuEntry {
            label: "Copy link address".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::CopyLink(link_url)));
        entries.push(MenuEntry {
            label: String::new(),
            enabled: false,
            separator: true,
        });
        actions.push(None);
    }

    if !selection_text.is_empty() || editable {
        if editable {
            entries.push(MenuEntry {
                label: "Cut".to_string(),
                enabled: !selection_text.is_empty(),
                separator: false,
            });
            actions.push(Some(IpcContextAction::CutSelection));
        }
        entries.push(MenuEntry {
            label: "Copy".to_string(),
            enabled: !selection_text.is_empty(),
            separator: false,
        });
        actions.push(Some(IpcContextAction::CopySelection));
        if editable {
            entries.push(MenuEntry {
                label: "Paste".to_string(),
                enabled: true,
                separator: false,
            });
            actions.push(Some(IpcContextAction::PasteClipboard));
        }
        entries.push(MenuEntry {
            label: "Select All".to_string(),
            enabled: true,
            separator: false,
        });
        actions.push(Some(IpcContextAction::SelectAll));
        entries.push(MenuEntry {
            label: String::new(),
            enabled: false,
            separator: true,
        });
        actions.push(None);
    }

    entries.push(MenuEntry {
        label: "Back".to_string(),
        enabled: can_go_back,
        separator: false,
    });
    actions.push(Some(IpcContextAction::Back));

    entries.push(MenuEntry {
        label: "Forward".to_string(),
        enabled: can_go_forward,
        separator: false,
    });
    actions.push(Some(IpcContextAction::Forward));

    entries.push(MenuEntry {
        label: "Reload".to_string(),
        enabled: true,
        separator: false,
    });
    actions.push(Some(IpcContextAction::Reload));

    PageMenu::new(
        entries,
        control,
        Box::new(CefMenuResponder {
            window,
            tab,
            actions,
            send_cmd,
            clipboard,
        }),
    )
    .with_context(context)
}

pub(crate) fn build_permission_dialog(
    tab: TabId,
    id: u32,
    origin: String,
    message: String,
    send_cmd: CommandSender,
) -> PageDialog {
    PageDialog::new(
        DialogKind::Permission,
        origin,
        message,
        String::new(),
        None,
        Box::new(CefPermissionResponder {
            tab,
            id,
            send_cmd,
            answered: false,
        }),
    )
}

pub(crate) fn build_auth_dialog(
    tab: TabId,
    id: u32,
    origin: String,
    message: String,
    send_cmd: CommandSender,
) -> PageDialog {
    PageDialog::new(
        DialogKind::Authentication,
        origin,
        message,
        String::new(),
        None,
        Box::new(CefAuthResponder {
            tab,
            id,
            send_cmd,
            answered: false,
        }),
    )
}

struct CefMenuResponder {
    window: u32,
    tab: TabId,
    actions: Vec<Option<IpcContextAction>>,
    send_cmd: CommandSender,
    clipboard: SharedClipboard,
}

impl MenuResponder for CefMenuResponder {
    fn select(self: Box<Self>, index: usize) {
        if let Some(Some(action)) = self.actions.into_iter().nth(index) {
            match action {
                IpcContextAction::CopyLink(url) => {
                    self.clipboard.write(&url);
                }
                IpcContextAction::PasteClipboard => {
                    if let Some(text) = self.clipboard.read() {
                        (self.send_cmd)(HostCommand::ClipboardPaste {
                            window: self.window,
                            text,
                        });
                    }
                }
                other => {
                    (self.send_cmd)(HostCommand::MenuAction {
                        tab: self.tab,
                        action: other,
                    });
                }
            }
        }
    }

    fn perform_action(self: Box<Self>, action: PageMenuAction) {
        match action {
            PageMenuAction::Paste => {
                if let Some(text) = self.clipboard.read() {
                    (self.send_cmd)(HostCommand::ClipboardPaste {
                        window: self.window,
                        text,
                    });
                }
            }
            PageMenuAction::DownloadUrl(url) => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::DownloadUrl(url),
                });
            }
            PageMenuAction::Cut => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::CutSelection,
                });
            }
            PageMenuAction::Copy => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::CopySelection,
                });
            }
            PageMenuAction::SelectAll => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::SelectAll,
                });
            }
            PageMenuAction::Back => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::Back,
                });
            }
            PageMenuAction::Forward => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::Forward,
                });
            }
            PageMenuAction::Reload => {
                (self.send_cmd)(HostCommand::MenuAction {
                    tab: self.tab,
                    action: IpcContextAction::Reload,
                });
            }
        }
    }

    fn dismiss(self: Box<Self>) {}
}

struct CefPermissionResponder {
    tab: TabId,
    id: u32,
    send_cmd: CommandSender,
    answered: bool,
}

impl CefPermissionResponder {
    fn respond(&mut self, allow: bool) {
        if self.answered {
            return;
        }
        self.answered = true;
        (self.send_cmd)(HostCommand::PermissionResponse {
            tab: self.tab,
            id: self.id,
            allow,
        });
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

struct CefAuthResponder {
    tab: TabId,
    id: u32,
    send_cmd: CommandSender,
    answered: bool,
}

impl CefAuthResponder {
    fn send_response(&mut self, credentials: Option<(String, String)>) {
        if self.answered {
            return;
        }
        self.answered = true;
        (self.send_cmd)(HostCommand::AuthResponse {
            tab: self.tab,
            id: self.id,
            credentials,
        });
    }
}

impl DialogResponder for CefAuthResponder {
    fn accept(mut self: Box<Self>, text: &str, password: &str) {
        self.send_response(Some((text.to_string(), password.to_string())));
    }

    fn cancel(mut self: Box<Self>) {
        self.send_response(None);
    }
}

impl Drop for CefAuthResponder {
    fn drop(&mut self) {
        self.send_response(None);
    }
}
