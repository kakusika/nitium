//! Engine-agnostic types and handles for page controls, events, and geometry.
//!
//! Each page request (`PageDialog`, `PageMenu`, `PageSelect`, `PageFilePicker`,
//! `PageColorPicker`) wraps an engine-supplied
//! responder trait object. Dropping a handle without answering is always safe: the
//! underlying engine responder's `Drop` implementation dismisses the control cleanly.

use std::path::PathBuf;

/// Stable identifier of a browser tab, unique for the lifetime of the browser.
pub type TabId = u32;

/// Identifies a control so the engine can later withdraw it (e.g. the page navigated away).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ControlId(pub u64);

/// A rectangle in device pixels, relative to the top-left corner of the page viewport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeviceRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

// -- Dialogs ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    /// `alert()`: a message and OK.
    Alert,
    /// `confirm()`: a message, OK and Cancel.
    Confirm,
    /// `prompt()`: a message, a text field, OK and Cancel.
    Prompt,
    /// A page asks to use a feature (location, camera, …): Allow and Deny.
    Permission,
    /// HTTP authentication: user name, password, Sign in and Cancel.
    Authentication,
}

/// Engine callback for answering a [`PageDialog`].
///
/// Dropping the responder without calling `accept` or `cancel` must dismiss the request.
pub trait DialogResponder {
    fn accept(self: Box<Self>, text: &str, password: &str);
    fn cancel(self: Box<Self>);
}

/// A modal question from a page.
pub struct PageDialog {
    kind: DialogKind,
    origin: String,
    message: String,
    default_text: String,
    control: Option<ControlId>,
    responder: Box<dyn DialogResponder>,
}

impl PageDialog {
    pub fn new(
        kind: DialogKind,
        origin: String,
        message: String,
        default_text: String,
        control: Option<ControlId>,
        responder: Box<dyn DialogResponder>,
    ) -> Self {
        Self {
            kind,
            origin,
            message,
            default_text,
            control,
            responder,
        }
    }

    pub fn kind(&self) -> DialogKind {
        self.kind
    }

    /// The site that is asking, for a heading the page cannot forge ("example.com says").
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    /// Initial value of the text field of a `prompt()`.
    pub fn default_text(&self) -> &str {
        &self.default_text
    }

    /// Present for dialogs the engine can withdraw (script dialogs).
    pub fn control_id(&self) -> Option<ControlId> {
        self.control
    }

    /// OK / Allow / Sign in. `text` is the prompt's answer or the user name; `password`
    /// is only used for authentication.
    pub fn accept(self, text: &str, password: &str) {
        self.responder.accept(text, password);
    }

    /// Cancel / Deny.
    pub fn cancel(self) {
        self.responder.cancel();
    }
}

// -- Context menus ---------------------------------------------------------------

/// One row of a menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
}

/// Contextual hit-test details captured on a page right-click so the shell can build
/// a user-customizable, icon-rich context menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageMenuContext {
    pub editable: bool,
    pub link_url: String,
    pub media_url: String,
    pub selection_text: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

/// Engine-side action invoked by the shell from a customized [`PageMenu`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageMenuAction {
    DownloadUrl(String),
    Cut,
    Copy,
    Paste,
    SelectAll,
    Back,
    Forward,
    Reload,
}

/// Engine callback for answering a [`PageMenu`].
pub trait MenuResponder {
    fn select(self: Box<Self>, index: usize);
    fn perform_action(self: Box<Self>, _action: PageMenuAction) {
        self.dismiss();
    }
    fn dismiss(self: Box<Self>);
}

/// A context menu (right click) on page content.
pub struct PageMenu {
    entries: Vec<MenuEntry>,
    control: ControlId,
    context: Option<PageMenuContext>,
    responder: Box<dyn MenuResponder>,
}

impl PageMenu {
    pub fn new(
        entries: Vec<MenuEntry>,
        control: ControlId,
        responder: Box<dyn MenuResponder>,
    ) -> Self {
        Self {
            entries,
            control,
            context: None,
            responder,
        }
    }

    pub fn with_context(mut self, context: PageMenuContext) -> Self {
        self.context = Some(context);
        self
    }

    pub fn entries(&self) -> &[MenuEntry] {
        &self.entries
    }

    pub fn context(&self) -> Option<&PageMenuContext> {
        self.context.as_ref()
    }

    pub fn control_id(&self) -> ControlId {
        self.control
    }

    /// Activates the entry at `index`; separators and disabled entries just close the menu.
    pub fn select(self, index: usize) {
        let valid = self
            .entries
            .get(index)
            .is_some_and(|entry| entry.enabled && !entry.separator);
        if valid {
            self.responder.select(index);
        } else {
            self.responder.dismiss();
        }
    }

    /// Executes an engine-side [`PageMenuAction`] from a shell-built custom menu.
    pub fn perform_action(self, action: PageMenuAction) {
        self.responder.perform_action(action);
    }

    pub fn dismiss(self) {
        self.responder.dismiss();
    }
}

// -- <select> drop-downs ---------------------------------------------------------

/// One row of a `<select>` list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectChoice {
    /// The option's identifier; what [`PageSelect::submit`] expects back. Meaningless
    /// for group headings.
    pub id: usize,
    pub label: String,
    /// False for disabled options and group headings.
    pub selectable: bool,
    /// An `<optgroup>` label rather than an option.
    pub heading: bool,
    /// An option inside an `<optgroup>`.
    pub indented: bool,
    pub selected: bool,
}

/// Engine callback for answering a [`PageSelect`].
pub trait SelectResponder {
    fn submit(self: Box<Self>, selected: Vec<usize>);
    fn dismiss(self: Box<Self>);
}

/// The drop-down of a `<select>` element.
pub struct PageSelect {
    area: DeviceRect,
    choices: Vec<SelectChoice>,
    multiple: bool,
    control: ControlId,
    responder: Box<dyn SelectResponder>,
}

impl PageSelect {
    pub fn new(
        area: DeviceRect,
        choices: Vec<SelectChoice>,
        multiple: bool,
        control: ControlId,
        responder: Box<dyn SelectResponder>,
    ) -> Self {
        Self {
            area,
            choices,
            multiple,
            control,
            responder,
        }
    }

    /// Where the `<select>` element is, in device pixels relative to the page.
    pub fn area(&self) -> DeviceRect {
        self.area
    }

    pub fn choices(&self) -> &[SelectChoice] {
        &self.choices
    }

    pub fn multiple(&self) -> bool {
        self.multiple
    }

    pub fn control_id(&self) -> ControlId {
        self.control
    }

    /// Applies the choice. `selected` holds the identifiers of the chosen options.
    pub fn submit(self, selected: Vec<usize>) {
        self.responder.submit(selected);
    }

    /// Closes the list without changing the selection.
    pub fn dismiss(self) {
        self.responder.dismiss();
    }
}

// -- File and colour pickers ---------------------------------------------------------

/// What a page's `<input type=file>` may be given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRequest {
    /// File name extensions (without the dot) the page accepts; empty means any file.
    pub extensions: Vec<String>,
    /// Several items may be chosen.
    pub multiple: bool,
    /// Folders are chosen instead of files.
    pub directories: bool,
}

/// Engine callback for answering a [`PageFilePicker`].
///
/// Dropping the responder without calling `choose` must dismiss the request.
pub trait FilePickerResponder {
    fn choose(self: Box<Self>, paths: Vec<PathBuf>);
    fn dismiss(self: Box<Self>);
}

/// A page asks for files (or folders) from the user's disk.
pub struct PageFilePicker {
    request: FileRequest,
    control: ControlId,
    responder: Box<dyn FilePickerResponder>,
}

impl PageFilePicker {
    pub fn new(
        request: FileRequest,
        control: ControlId,
        responder: Box<dyn FilePickerResponder>,
    ) -> Self {
        Self {
            request,
            control,
            responder,
        }
    }

    pub fn request(&self) -> &FileRequest {
        &self.request
    }

    pub fn control_id(&self) -> ControlId {
        self.control
    }

    /// Hands the chosen items to the page. Choosing nothing is a dismissal.
    pub fn choose(self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            self.responder.dismiss();
        } else {
            self.responder.choose(paths);
        }
    }

    /// Leaves the page's selection as it was.
    pub fn dismiss(self) {
        self.responder.dismiss();
    }
}

/// An opaque color, as a page's `<input type=color>` holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

impl Rgb {
    /// Reads `#rrggbb` or `#rgb`, with or without the `#`, in any case, ignoring
    /// surrounding whitespace.
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.trim();
        let digits = digits.strip_prefix('#').unwrap_or(digits);
        if !digits.is_ascii() {
            return None;
        }
        let channel = |hex: &str| u8::from_str_radix(hex, 16).ok();
        match digits.len() {
            6 => Some(Self {
                red: channel(&digits[0..2])?,
                green: channel(&digits[2..4])?,
                blue: channel(&digits[4..6])?,
            }),
            3 => {
                // `#abc` is `#aabbcc`.
                let short = |i: usize| channel(&digits[i..i + 1]).map(|v| v * 17);
                Some(Self {
                    red: short(0)?,
                    green: short(1)?,
                    blue: short(2)?,
                })
            }
            _ => None,
        }
    }

    /// `#rrggbb` in lower case, the form `<input type=color>` reports.
    pub fn to_hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.red, self.green, self.blue)
    }
}

/// Engine callback for answering a [`PageColorPicker`].
///
/// Dropping the responder without calling `choose` must leave the color unchanged.
pub trait ColorPickerResponder {
    fn choose(self: Box<Self>, color: Rgb);
    fn dismiss(self: Box<Self>);
}

/// A page's `<input type=color>` asks the user for a color.
pub struct PageColorPicker {
    area: DeviceRect,
    current: Option<Rgb>,
    control: ControlId,
    responder: Box<dyn ColorPickerResponder>,
}

impl PageColorPicker {
    pub fn new(
        area: DeviceRect,
        current: Option<Rgb>,
        control: ControlId,
        responder: Box<dyn ColorPickerResponder>,
    ) -> Self {
        Self {
            area,
            current,
            control,
            responder,
        }
    }

    /// Where the `<input>` element is, in device pixels relative to the page.
    pub fn area(&self) -> DeviceRect {
        self.area
    }

    /// The element's color when the picker opened, if it has one.
    pub fn current(&self) -> Option<Rgb> {
        self.current
    }

    pub fn control_id(&self) -> ControlId {
        self.control
    }

    pub fn choose(self, color: Rgb) {
        self.responder.choose(color);
    }

    /// Leaves the color as it was.
    pub fn dismiss(self) {
        self.responder.dismiss();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    struct MockMenuResponder(Rc<Cell<Option<usize>>>);
    impl MenuResponder for MockMenuResponder {
        fn select(self: Box<Self>, index: usize) {
            self.0.set(Some(index));
        }
        fn dismiss(self: Box<Self>) {
            self.0.set(None);
        }
    }

    struct MockFileResponder(Rc<std::cell::RefCell<Option<Vec<PathBuf>>>>);
    impl FilePickerResponder for MockFileResponder {
        fn choose(self: Box<Self>, paths: Vec<PathBuf>) {
            *self.0.borrow_mut() = Some(paths);
        }
        fn dismiss(self: Box<Self>) {
            *self.0.borrow_mut() = None;
        }
    }

    fn file_picker(answer: &Rc<std::cell::RefCell<Option<Vec<PathBuf>>>>) -> PageFilePicker {
        let request = FileRequest {
            extensions: vec!["png".into()],
            multiple: true,
            directories: false,
        };
        PageFilePicker::new(request, ControlId(7), Box::new(MockFileResponder(answer.clone())))
    }

    #[test]
    fn file_picker_hands_over_the_chosen_paths() {
        let answer = Rc::new(std::cell::RefCell::new(None));
        let picker = file_picker(&answer);
        assert!(picker.request().multiple);
        picker.choose(vec![PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.png")]);
        assert_eq!(
            answer.borrow().as_deref(),
            Some(&[PathBuf::from("/tmp/a.png"), PathBuf::from("/tmp/b.png")][..])
        );
    }

    #[test]
    fn choosing_no_file_is_a_dismissal() {
        let answer = Rc::new(std::cell::RefCell::new(Some(vec![PathBuf::from("/old")])));
        file_picker(&answer).choose(Vec::new());
        assert_eq!(*answer.borrow(), None);
    }

    #[test]
    fn hex_colors_round_trip() {
        let teal = Rgb {
            red: 0x10,
            green: 0xb9,
            blue: 0x81,
        };
        assert_eq!(Rgb::from_hex("#10b981"), Some(teal));
        assert_eq!(Rgb::from_hex("  10B981 "), Some(teal));
        assert_eq!(teal.to_hex(), "#10b981");
        assert_eq!(
            Rgb::from_hex("#abc"),
            Some(Rgb {
                red: 0xaa,
                green: 0xbb,
                blue: 0xcc
            })
        );
    }

    #[test]
    fn malformed_hex_colors_are_rejected() {
        for text in ["", "#", "#12345", "#1234567", "#gg0000", "red", "#ａｂｃ"] {
            assert_eq!(Rgb::from_hex(text), None, "{text:?}");
        }
    }

    #[test]
    fn disabled_or_separator_menu_entry_dismisses() {
        let chosen = Rc::new(Cell::new(Some(99)));
        let entries = vec![
            MenuEntry {
                label: "Back".into(),
                enabled: false,
                separator: false,
            },
            MenuEntry {
                label: String::new(),
                enabled: true,
                separator: true,
            },
            MenuEntry {
                label: "Reload".into(),
                enabled: true,
                separator: false,
            },
        ];

        let menu = PageMenu::new(
            entries.clone(),
            ControlId(1),
            Box::new(MockMenuResponder(chosen.clone())),
        );
        menu.select(0);
        assert_eq!(chosen.get(), None);

        let menu = PageMenu::new(
            entries.clone(),
            ControlId(1),
            Box::new(MockMenuResponder(chosen.clone())),
        );
        menu.select(1);
        assert_eq!(chosen.get(), None);

        let menu = PageMenu::new(
            entries,
            ControlId(1),
            Box::new(MockMenuResponder(chosen.clone())),
        );
        menu.select(2);
        assert_eq!(chosen.get(), Some(2));
    }
}
