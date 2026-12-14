//! Customizable context menu model: contexts, commands, default layouts, and composition.
//!
//! Each right-click context (`page`, `link`, `image`, `selection`, `editable`, `tab`) owns an
//! ordered list of [`MenuEntrySpec`] items (commands and separators). When multiple page
//! contexts apply simultaneously (for example, a linked image), [`MenuConfig::compose`] merges
//! their sections in order, deduplicates commands, and collapses redundant separators.

use std::collections::BTreeMap;

/// Context slot for a right-click menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MenuContext {
    Page,
    Link,
    Image,
    Selection,
    Editable,
    Tab,
}

impl MenuContext {
    pub const ALL: [Self; 6] = [
        Self::Page,
        Self::Link,
        Self::Image,
        Self::Selection,
        Self::Editable,
        Self::Tab,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Page => "page",
            Self::Link => "link",
            Self::Image => "image",
            Self::Selection => "selection",
            Self::Editable => "editable",
            Self::Tab => "tab",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim() {
            "page" => Some(Self::Page),
            "link" => Some(Self::Link),
            "image" => Some(Self::Image),
            "selection" => Some(Self::Selection),
            "editable" => Some(Self::Editable),
            "tab" => Some(Self::Tab),
            _ => None,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Page => "Page",
            Self::Link => "Link",
            Self::Image => "Image",
            Self::Selection => "Selection",
            Self::Editable => "Text Field",
            Self::Tab => "Tab",
        }
    }
}

/// Stable browser command that can be placed in a context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuCommand {
    // Link
    OpenLinkNewTab,
    OpenLinkNewWindow,
    CopyLink,
    // Image / media
    DownloadImage,
    OpenImageNewTab,
    OpenImageNewWindow,
    CopyImageAddress,
    // Selection
    SearchSelection,
    // Editing / clipboard
    Cut,
    Copy,
    Paste,
    SelectAll,
    // Page navigation & actions
    Back,
    Forward,
    Reload,
    BookmarkPage,
    CopyPageUrl,
    NewWindow,
    // Tab actions
    TabEdit,
    TabPin,
    TabReload,
    TabDuplicate,
    TabOpenNewWindow,
    TabCopyUrl,
    TabClose,
    TabCloseOthers,
}

impl MenuCommand {
    pub const fn id(self) -> &'static str {
        match self {
            Self::OpenLinkNewTab => "open-link-new-tab",
            Self::OpenLinkNewWindow => "open-link-new-window",
            Self::CopyLink => "copy-link",
            Self::DownloadImage => "download-image",
            Self::OpenImageNewTab => "open-image-new-tab",
            Self::OpenImageNewWindow => "open-image-new-window",
            Self::CopyImageAddress => "copy-image-address",
            Self::SearchSelection => "search-selection",
            Self::Cut => "cut",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::SelectAll => "select-all",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Reload => "reload",
            Self::BookmarkPage => "bookmark-page",
            Self::CopyPageUrl => "copy-page-url",
            Self::NewWindow => "new-window",
            Self::TabEdit => "tab-edit",
            Self::TabPin => "tab-pin",
            Self::TabReload => "tab-reload",
            Self::TabDuplicate => "tab-duplicate",
            Self::TabOpenNewWindow => "tab-open-new-window",
            Self::TabCopyUrl => "tab-copy-url",
            Self::TabClose => "tab-close",
            Self::TabCloseOthers => "tab-close-others",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim() {
            "open-link-new-tab" => Some(Self::OpenLinkNewTab),
            "open-link-new-window" => Some(Self::OpenLinkNewWindow),
            "copy-link" => Some(Self::CopyLink),
            "download-image" => Some(Self::DownloadImage),
            "open-image-new-tab" => Some(Self::OpenImageNewTab),
            "open-image-new-window" => Some(Self::OpenImageNewWindow),
            "copy-image-address" => Some(Self::CopyImageAddress),
            "search-selection" => Some(Self::SearchSelection),
            "cut" => Some(Self::Cut),
            "copy" => Some(Self::Copy),
            "paste" => Some(Self::Paste),
            "select-all" => Some(Self::SelectAll),
            "back" => Some(Self::Back),
            "forward" => Some(Self::Forward),
            "reload" => Some(Self::Reload),
            "bookmark-page" => Some(Self::BookmarkPage),
            "copy-page-url" => Some(Self::CopyPageUrl),
            "new-window" => Some(Self::NewWindow),
            "tab-edit" => Some(Self::TabEdit),
            "tab-pin" => Some(Self::TabPin),
            "tab-reload" => Some(Self::TabReload),
            "tab-duplicate" => Some(Self::TabDuplicate),
            "tab-open-new-window" => Some(Self::TabOpenNewWindow),
            "tab-copy-url" => Some(Self::TabCopyUrl),
            "tab-close" => Some(Self::TabClose),
            "tab-close-others" => Some(Self::TabCloseOthers),
            _ => None,
        }
    }

    pub const fn default_label(self) -> &'static str {
        match self {
            Self::OpenLinkNewTab => "Open link in new tab",
            Self::OpenLinkNewWindow => "Open link in new window",
            Self::CopyLink => "Copy link address",
            Self::DownloadImage => "Save image",
            Self::OpenImageNewTab => "Open image in new tab",
            Self::OpenImageNewWindow => "Open image in new window",
            Self::CopyImageAddress => "Copy image address",
            Self::SearchSelection => "Search selected text",
            Self::Cut => "Cut",
            Self::Copy => "Copy",
            Self::Paste => "Paste",
            Self::SelectAll => "Select all",
            Self::Back => "Back",
            Self::Forward => "Forward",
            Self::Reload => "Reload",
            Self::BookmarkPage => "Bookmark this page",
            Self::CopyPageUrl => "Copy page address",
            Self::NewWindow => "New window",
            Self::TabEdit => "Edit tab...",
            Self::TabPin => "Pin tab",
            Self::TabReload => "Reload",
            Self::TabDuplicate => "Duplicate tab",
            Self::TabOpenNewWindow => "Open in new window",
            Self::TabCopyUrl => "Copy address",
            Self::TabClose => "Close tab",
            Self::TabCloseOthers => "Close other tabs",
        }
    }

    /// Tabler icon name rendered next to this command in the menu UI.
    pub const fn icon(self) -> &'static str {
        match self {
            Self::OpenLinkNewTab => "external-link",
            Self::OpenLinkNewWindow => "app-window",
            Self::CopyLink => "link",
            Self::DownloadImage => "download",
            Self::OpenImageNewTab => "photo",
            Self::OpenImageNewWindow => "app-window",
            Self::CopyImageAddress => "copy",
            Self::SearchSelection => "search",
            Self::Cut => "scissors",
            Self::Copy => "copy",
            Self::Paste => "clipboard",
            Self::SelectAll => "select-all",
            Self::Back => "arrow-left",
            Self::Forward => "arrow-right",
            Self::Reload => "refresh",
            Self::BookmarkPage => "bookmark",
            Self::CopyPageUrl => "link",
            Self::NewWindow => "app-window",
            Self::TabEdit => "pencil",
            Self::TabPin => "pin",
            Self::TabReload => "refresh",
            Self::TabDuplicate => "copy-plus",
            Self::TabOpenNewWindow => "app-window",
            Self::TabCopyUrl => "link",
            Self::TabClose => "x",
            Self::TabCloseOthers => "trash",
        }
    }

    /// Commands that make sense when customizing `ctx`.
    pub const fn available_for(ctx: MenuContext) -> &'static [Self] {
        match ctx {
            MenuContext::Page => &[
                Self::Back,
                Self::Forward,
                Self::Reload,
                Self::BookmarkPage,
                Self::CopyPageUrl,
                Self::NewWindow,
                Self::SelectAll,
            ],
            MenuContext::Link => &[
                Self::OpenLinkNewTab,
                Self::OpenLinkNewWindow,
                Self::CopyLink,
            ],
            MenuContext::Image => &[
                Self::DownloadImage,
                Self::OpenImageNewTab,
                Self::OpenImageNewWindow,
                Self::CopyImageAddress,
            ],
            MenuContext::Selection => &[Self::SearchSelection, Self::Copy, Self::SelectAll],
            MenuContext::Editable => &[
                Self::Cut,
                Self::Copy,
                Self::Paste,
                Self::SelectAll,
                Self::SearchSelection,
            ],
            MenuContext::Tab => &[
                Self::TabEdit,
                Self::TabPin,
                Self::TabReload,
                Self::TabDuplicate,
                Self::TabOpenNewWindow,
                Self::TabCopyUrl,
                Self::TabClose,
                Self::TabCloseOthers,
            ],
        }
    }
}

/// A single item in a customizable menu layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntrySpec {
    Command(MenuCommand),
    Separator,
}

impl MenuEntrySpec {
    pub const SEPARATOR_TOKEN: &'static str = "---";

    pub fn to_token(&self) -> &'static str {
        match self {
            Self::Command(cmd) => cmd.id(),
            Self::Separator => Self::SEPARATOR_TOKEN,
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        let trimmed = token.trim();
        if trimmed == Self::SEPARATOR_TOKEN || trimmed == "separator" {
            Some(Self::Separator)
        } else {
            MenuCommand::from_id(trimmed).map(Self::Command)
        }
    }
}

/// Default menu items for `ctx`.
pub fn default_items(ctx: MenuContext) -> Vec<MenuEntrySpec> {
    use MenuCommand::*;
    use MenuEntrySpec::{Command, Separator};

    match ctx {
        MenuContext::Page => vec![
            Command(Back),
            Command(Forward),
            Command(Reload),
            Separator,
            Command(BookmarkPage),
            Command(CopyPageUrl),
            Command(NewWindow),
        ],
        MenuContext::Link => vec![
            Command(OpenLinkNewTab),
            Command(OpenLinkNewWindow),
            Command(CopyLink),
        ],
        MenuContext::Image => vec![
            Command(DownloadImage),
            Command(OpenImageNewTab),
            Command(OpenImageNewWindow),
            Command(CopyImageAddress),
        ],
        MenuContext::Selection => vec![Command(SearchSelection), Command(Copy)],
        MenuContext::Editable => vec![
            Command(Cut),
            Command(Copy),
            Command(Paste),
            Command(SelectAll),
        ],
        MenuContext::Tab => vec![
            Command(TabEdit),
            Command(TabPin),
            Command(TabReload),
            Command(TabDuplicate),
            Command(TabOpenNewWindow),
            Command(TabCopyUrl),
            Separator,
            Command(TabClose),
            Command(TabCloseOthers),
        ],
    }
}

/// User-customizable context menu layouts across all [`MenuContext`] slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuConfig {
    sections: BTreeMap<MenuContext, Vec<MenuEntrySpec>>,
}

impl Default for MenuConfig {
    fn default() -> Self {
        let mut sections = BTreeMap::new();
        for ctx in MenuContext::ALL {
            sections.insert(ctx, default_items(ctx));
        }
        Self { sections }
    }
}

impl MenuConfig {
    pub fn items(&self, ctx: MenuContext) -> &[MenuEntrySpec] {
        self.sections
            .get(&ctx)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn set_items(&mut self, ctx: MenuContext, items: Vec<MenuEntrySpec>) {
        self.sections.insert(ctx, normalize_items(items));
    }

    pub fn move_item(&mut self, ctx: MenuContext, index: usize, delta: isize) -> bool {
        let Some(list) = self.sections.get_mut(&ctx) else {
            return false;
        };
        if index >= list.len() {
            return false;
        }
        let target = index as isize + delta;
        if target < 0 || target as usize >= list.len() {
            return false;
        }
        list.swap(index, target as usize);
        true
    }

    pub fn remove_item(&mut self, ctx: MenuContext, index: usize) -> bool {
        let Some(list) = self.sections.get_mut(&ctx) else {
            return false;
        };
        if index >= list.len() {
            return false;
        }
        list.remove(index);
        let cleaned = normalize_items(std::mem::take(list));
        *list = cleaned;
        true
    }

    pub fn push_command(&mut self, ctx: MenuContext, cmd: MenuCommand) {
        let list = self.sections.entry(ctx).or_default();
        list.push(MenuEntrySpec::Command(cmd));
    }

    pub fn push_separator(&mut self, ctx: MenuContext) {
        let list = self.sections.entry(ctx).or_default();
        if !list.is_empty() && !matches!(list.last(), Some(MenuEntrySpec::Separator)) {
            list.push(MenuEntrySpec::Separator);
        }
    }

    pub fn reset_context(&mut self, ctx: MenuContext) {
        self.sections.insert(ctx, default_items(ctx));
    }

    pub fn reset_all(&mut self) {
        *self = Self::default();
    }

    /// Composes multiple active contexts (e.g. `[Image, Link, Page]`) into a single menu:
    /// - Inserts a separator between non-empty context sections.
    /// - Deduplicates repeated commands (first occurrence wins).
    /// - Strips leading, trailing, and consecutive separators.
    pub fn compose(&self, contexts: &[MenuContext]) -> Vec<MenuEntrySpec> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for &ctx in contexts {
            let section = self.items(ctx);
            if section.is_empty() {
                continue;
            }
            let start_len = out.len();
            if !out.is_empty() {
                out.push(MenuEntrySpec::Separator);
            }
            let mut added_command = false;
            for item in section {
                match item {
                    MenuEntrySpec::Command(cmd) => {
                        if seen.insert(*cmd) {
                            out.push(MenuEntrySpec::Command(*cmd));
                            added_command = true;
                        }
                    }
                    MenuEntrySpec::Separator => {
                        if added_command {
                            out.push(MenuEntrySpec::Separator);
                        }
                    }
                }
            }
            if !added_command {
                out.truncate(start_len);
            }
        }

        normalize_items(out)
    }
}

/// Collapses consecutive separators and trims leading/trailing separators.
fn normalize_items(items: Vec<MenuEntrySpec>) -> Vec<MenuEntrySpec> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            MenuEntrySpec::Separator => {
                if !out.is_empty() && !matches!(out.last(), Some(MenuEntrySpec::Separator)) {
                    out.push(MenuEntrySpec::Separator);
                }
            }
            cmd @ MenuEntrySpec::Command(_) => out.push(cmd),
        }
    }
    while matches!(out.last(), Some(MenuEntrySpec::Separator)) {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_covers_all_contexts() {
        let cfg = MenuConfig::default();
        for ctx in MenuContext::ALL {
            assert!(
                !cfg.items(ctx).is_empty(),
                "default items for {ctx:?} should not be empty"
            );
        }
    }

    #[test]
    fn compose_deduplicates_commands_and_cleans_separators() {
        let cfg = MenuConfig::default();
        // Selection and Editable both include `Copy`.
        let composed = cfg.compose(&[
            MenuContext::Selection,
            MenuContext::Editable,
            MenuContext::Page,
        ]);
        let copy_count = composed
            .iter()
            .filter(|i| matches!(i, MenuEntrySpec::Command(MenuCommand::Copy)))
            .count();
        assert_eq!(copy_count, 1);
        assert!(!matches!(composed.first(), Some(MenuEntrySpec::Separator)));
        assert!(!matches!(composed.last(), Some(MenuEntrySpec::Separator)));
        for pair in composed.windows(2) {
            assert!(
                !(matches!(pair[0], MenuEntrySpec::Separator)
                    && matches!(pair[1], MenuEntrySpec::Separator)),
                "no consecutive separators"
            );
        }
    }

    #[test]
    fn move_remove_and_reset_work() {
        let mut cfg = MenuConfig::default();
        let orig_first = cfg.items(MenuContext::Link)[0].clone();
        let orig_second = cfg.items(MenuContext::Link)[1].clone();
        assert!(cfg.move_item(MenuContext::Link, 0, 1));
        assert_eq!(cfg.items(MenuContext::Link)[0], orig_second);
        assert_eq!(cfg.items(MenuContext::Link)[1], orig_first);

        assert!(cfg.remove_item(MenuContext::Link, 0));
        assert_eq!(cfg.items(MenuContext::Link).len(), 2);

        cfg.reset_context(MenuContext::Link);
        assert_eq!(cfg.items(MenuContext::Link), default_items(MenuContext::Link));
    }

    #[test]
    fn tokens_round_trip_for_every_command() {
        for ctx in MenuContext::ALL {
            for &cmd in MenuCommand::available_for(ctx) {
                let spec = MenuEntrySpec::Command(cmd);
                assert_eq!(MenuEntrySpec::from_token(spec.to_token()), Some(spec));
            }
        }
        assert_eq!(
            MenuEntrySpec::from_token(MenuEntrySpec::SEPARATOR_TOKEN),
            Some(MenuEntrySpec::Separator)
        );
    }
}
