//! Browser application state: the tab list, the address bar and the glue between
//! the Slint UI, the [`WebEngine`] and the persistent stores of `nitium-core`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use nitium_core::bookmarks::Bookmarks;
use nitium_core::controls::{
    ControlId, DeviceRect, DialogKind, FileRequest, PageColorPicker, PageDialog, PageFilePicker,
    PageMenu, PageSelect, Rgb, TabId,
};
use nitium_core::favicons::{self, FaviconCache};
use nitium_core::find::{self, FindCommand};
use nitium_core::history::History;
use nitium_core::ime::{ImeAction, ImeState};
use nitium_core::input::{self, BLANK_URL, InternalPage};
use nitium_core::notes::{self, NotesStore};
use nitium_core::profile::Profile;
use nitium_core::session::{Session, SessionTab};
use nitium_core::settings::{SEARCH_PRESETS, Settings, SettingsExt};
use nitium_core::shortcuts::{self, Modifiers, Shortcut};
use nitium_core::tabs::{CloseOutcome, PinOutcome, TabEntry, TabList};
use nitium_core::unix_now;
use nitium_core::workspaces::{PinnedTreeEntry, Workspace, Workspaces};
use nitium_core::zoom;
use slint::platform::Key;
use slint::{Global, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::{
    BookmarkItem, BrowserEvent, BrowserLogic, DialogOwner, EngineConfig, EngineFactory,
    HistoryItem, MenuRow, NoteItem, SidebarPinnedRow, SuggestionInfo, TabInfo, Tokens, WebEngine,
    WebviewLogic, WorkspaceInfo,
};

const MAX_SUGGESTIONS: usize = 8;
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(30);
const NOTE_AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(400);
/// How long to wait after an input-method preedit is cleared for a commit to follow.
const IME_SETTLE_DELAY: Duration = Duration::from_millis(40);

static STARTUP_TRACE_ORIGIN: OnceLock<Option<Instant>> = OnceLock::new();

/// Logs elapsed startup time since the first traced stage when `NITIUM_TRACE_STARTUP` is set.
pub fn trace_startup(stage: &str) {
    let origin = STARTUP_TRACE_ORIGIN
        .get_or_init(|| std::env::var_os("NITIUM_TRACE_STARTUP").map(|_| Instant::now()));
    if let Some(origin) = origin {
        eprintln!(
            "nitium[startup +{:.1}ms]: {stage}",
            origin.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// The popup menu currently shown, with what is needed to answer it.
enum Popup {
    Menu(PageMenu),
    Select {
        select: PageSelect,
        /// Identifiers of the options chosen so far (a multi-select is applied on close).
        chosen: Vec<usize>,
    },
}

impl Popup {
    fn control_id(&self) -> ControlId {
        match self {
            Popup::Menu(menu) => menu.control_id(),
            Popup::Select { select, .. } => select.control_id(),
        }
    }
}

/// Abstraction over the host window: scaling, redraw requests, system backdrop state,
/// and what the host does with a newly applied theme beyond the `Tokens` global (e.g. its
/// own widget palette or window backdrop mode).
#[derive(Clone)]
pub struct BrowserHost {
    pub scale_factor: Rc<dyn Fn() -> f32>,
    pub request_redraw: Rc<dyn Fn()>,
    pub refresh_rate: Rc<dyn Fn() -> u32>,
    pub backdrop: Rc<dyn Fn() -> bool>,
    pub theme_applied: Rc<dyn Fn(&origiri_theme::ResolvedTheme, bool)>,
    /// Asks the user for files (or folders) on the host's own terms, then hands the chosen
    /// paths to the callback (none: the user cancelled).
    pub pick_files: Rc<dyn Fn(FileRequest, Box<dyn FnOnce(Vec<PathBuf>)>)>,
}

impl BrowserHost {
    pub fn new<FScale, FRedraw>(scale_factor: FScale, request_redraw: FRedraw) -> Self
    where
        FScale: Fn() -> f32 + 'static,
        FRedraw: Fn() + 'static,
    {
        Self {
            scale_factor: Rc::new(scale_factor),
            request_redraw: Rc::new(request_redraw),
            refresh_rate: Rc::new(|| 60),
            backdrop: Rc::new(|| false),
            theme_applied: Rc::new(|_, _| {}),
            // A host without a file dialog leaves the page's selection as it was.
            pick_files: Rc::new(|_, done| done(Vec::new())),
        }
    }

    /// Reports the host display's refresh rate in Hz (defaulting to 60).
    pub fn with_refresh_rate(mut self, hz: impl Fn() -> u32 + 'static) -> Self {
        self.refresh_rate = Rc::new(hz);
        self
    }

    /// Reports whether the host window currently uses a transparent system backdrop.
    pub fn with_backdrop(mut self, active: impl Fn() -> bool + 'static) -> Self {
        self.backdrop = Rc::new(active);
        self
    }

    /// Asks the user for files with `pick`, which hands the chosen paths (none: cancelled)
    /// to its callback, now or later.
    pub fn on_pick_files(
        mut self,
        pick: impl Fn(FileRequest, Box<dyn FnOnce(Vec<PathBuf>)>) + 'static,
    ) -> Self {
        self.pick_files = Rc::new(pick);
        self
    }

    /// Also hands every applied theme and its `is_dark` flag to `apply`.
    pub fn on_theme_applied(
        mut self,
        apply: impl Fn(&origiri_theme::ResolvedTheme, bool) + 'static,
    ) -> Self {
        self.theme_applied = Rc::new(apply);
        self
    }

    /// Applies the theme `settings` pick to `tokens` and the host. Returns whether it is
    /// dark.
    fn apply_theme(&self, tokens: &Tokens, settings: &Settings) -> bool {
        let (theme, is_dark) = crate::theme::resolve_theme(settings, (self.backdrop)());
        crate::theme::push_to_tokens(tokens, &theme);
        (self.theme_applied)(&theme, is_dark);
        is_dark
    }

    pub fn scale_factor(&self) -> f32 {
        (self.scale_factor)()
    }

    pub fn refresh_rate(&self) -> u32 {
        (self.refresh_rate)()
    }

    pub fn request_redraw(&self) {
        (self.request_redraw)();
    }
}

pub struct BrowserApp {
    weak_self: Weak<BrowserApp>,
    host: BrowserHost,
    browser: slint::Weak<BrowserLogic<'static>>,
    webview: slint::Weak<WebviewLogic<'static>>,
    tokens: slint::Weak<Tokens<'static>>,
    engine_factory: EngineFactory,
    engine_init_scheduled: Cell<bool>,
    engine: RefCell<Option<Box<dyn WebEngine>>>,
    /// Pure domain model for open tabs and the closed-tab stack.
    tab_list: RefCell<TabList>,
    /// Slint view model mirrored from `tab_list`.
    tabs: Rc<VecModel<TabInfo>>,
    /// Flattened pinned-tree view model (Tomet section folders + pinned tabs) for the sidebar.
    sidebar_pinned_rows: Rc<VecModel<SidebarPinnedRow>>,
    /// Collapsed folder keys (`"<workspace_id>:<folder_path>"`).
    collapsed_folders: RefCell<HashSet<String>>,
    /// Ordered in-memory workspaces and active workspace selection.
    workspaces: RefCell<Workspaces>,
    /// Tab lists (including live WebViews) for inactive workspaces.
    inactive_tabs: RefCell<HashMap<String, TabList>>,
    /// Workspaces whose persisted session / `.tmt` pinned tabs have been loaded in this run.
    loaded_workspaces: RefCell<HashSet<String>>,
    /// Slint view model mirrored from `workspaces` (filtered by `workspace_query`).
    workspaces_model: Rc<VecModel<WorkspaceInfo>>,
    /// Current filter text in the workspace switcher menu.
    workspace_query: RefCell<String>,
    /// Pages to open once the engine is up, and the index of the one to show.
    start_tabs: Vec<SessionTab>,
    start_active: usize,
    lazy_id_counter: Cell<u32>,
    /// Last time each loaded tab was active (used to discard idle background tabs).
    tab_last_active: RefCell<HashMap<TabId, Instant>>,
    /// Inactivity timeout after which unpinned background tabs are discarded (`None` = disabled).
    tab_discard_timeout: Option<Duration>,
    dark_mode: Cell<bool>,

    /// `None` when no profile directory could be determined; nothing is persisted then.
    profile: Option<Profile>,
    settings: RefCell<Settings>,
    bookmarks: RefCell<Bookmarks>,
    history: RefCell<History>,
    favicons: FaviconCache,
    favicon_images: RefCell<HashMap<String, Option<Image>>>,
    notes: RefCell<NotesStore>,
    dirty_notes: RefCell<HashSet<String>>,
    note_autosave: slint::Timer,
    autosave: slint::Timer,
    ime: RefCell<ImeState>,
    /// Questions waiting for the user, oldest first.
    dialogs: RefCell<Vec<(DialogOwner, PageDialog)>>,
    popup: RefCell<Option<Popup>>,
    menu_rows: Rc<VecModel<MenuRow>>,
    /// Where the pointer last was over the page, in physical pixels (a right click opens
    /// its context menu there).
    last_pointer: Cell<(f32, f32)>,
    /// File requests waiting for the host's file dialog.
    file_pickers: RefCell<Vec<(TabId, PageFilePicker)>>,
    /// The color request on screen.
    color_picker: RefCell<Option<(TabId, PageColorPicker)>>,
    /// The last color change came from the hex field (so the field is not rewritten).
    color_hex_typed: Cell<bool>,
}

/// Default inactivity duration before an unpinned background tab is discarded (15 minutes).
const DEFAULT_TAB_DISCARD_SECS: u64 = 15 * 60;

fn resolve_tab_discard_timeout() -> Option<Duration> {
    match std::env::var("NITIUM_TAB_DISCARD_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
    {
        Some(0) => None,
        Some(secs) => Some(Duration::from_secs(secs)),
        None => Some(Duration::from_secs(DEFAULT_TAB_DISCARD_SECS)),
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

fn format_timestamp(unix_secs: u64) -> String {
    let now = unix_now();
    if now >= unix_secs {
        let diff = now - unix_secs;
        if diff < 60 {
            return "Just now".to_string();
        } else if diff < 3600 {
            return format!("{}m ago", diff / 60);
        } else if diff < 86400 {
            return format!("{}h ago", diff / 3600);
        } else if diff < 86400 * 7 {
            return format!("{}d ago", diff / 86400);
        }
    }
    let days = unix_secs / 86400;
    format!("{days}d after 1970")
}

struct StartupPages {
    tabs: Vec<SessionTab>,
    active: usize,
    closed_urls: Vec<String>,
}

/// Reconciles a persisted [`Session`] against the workspace's declared `.tmt` pinned URLs.
///
/// `.tmt` is the source of truth for which pinned tabs exist and in what order:
/// - Each `home_url` in `pinned_urls` reuses a matching `SessionTab` from `session.tabs`
///   (preserving its runtime URL and title) or creates a fresh pinned entry.
/// - Stale pinned tabs in `session.tabs` whose `pinned_home_url` is no longer in
///   `pinned_urls` are dropped.
/// - Unpinned tabs are preserved in order after all pinned tabs.
/// - `active` tracks whichever tab was active, or defaults to `0` clamped to the new list.
fn reconcile_workspace_session(session: Session, pinned_urls: &[String]) -> Session {
    let old_active = session.active;
    let mut remaining: Vec<(usize, SessionTab)> = session.tabs.into_iter().enumerate().collect();
    let mut rebuilt = Vec::with_capacity(pinned_urls.len() + remaining.len());
    let mut new_active = None;

    for home_url in pinned_urls {
        if let Some(pos) = remaining
            .iter()
            .position(|(_, tab)| tab.pinned_home_url.as_deref() == Some(home_url.as_str()))
        {
            let (orig_idx, tab) = remaining.remove(pos);
            if orig_idx == old_active {
                new_active = Some(rebuilt.len());
            }
            rebuilt.push(tab);
        } else {
            rebuilt.push(SessionTab::pinned(home_url.clone(), "", home_url.clone()));
        }
    }

    for (orig_idx, tab) in remaining {
        if tab.pinned_home_url.is_none() {
            if orig_idx == old_active {
                new_active = Some(rebuilt.len());
            }
            rebuilt.push(tab);
        }
    }

    let active = new_active.unwrap_or(0).min(rebuilt.len().saturating_sub(1));
    Session {
        workspace_id: session.workspace_id,
        tabs: rebuilt,
        active,
        closed_urls: session.closed_urls,
    }
}

/// Decides what to open at startup: command-line pages, else the reconciled workspace session
/// (with `.tmt` pinned tabs even on a fresh session or when `restore_session` is disabled),
/// else the home page.
fn startup_pages(
    cli_args: &[String],
    profile: Option<&Profile>,
    settings: &Settings,
    active_workspace_id: &str,
    pinned_urls: &[String],
) -> StartupPages {
    if !cli_args.is_empty() {
        let tabs = cli_args
            .iter()
            .map(|arg| SessionTab::new(input::resolve(arg, &settings.search_url), ""))
            .collect();
        return StartupPages {
            tabs,
            active: 0,
            closed_urls: Vec::new(),
        };
    }
    let session = if settings.restore_session
        && let Some(profile) = profile
    {
        Session::load_workspace(profile, active_workspace_id)
    } else {
        Session::default().with_workspace(active_workspace_id)
    };
    let reconciled = reconcile_workspace_session(session, pinned_urls);
    if !reconciled.tabs.is_empty() {
        return StartupPages {
            tabs: reconciled.tabs,
            active: reconciled.active,
            closed_urls: reconciled.closed_urls,
        };
    }
    let home = input::resolve(&settings.home_url, &settings.search_url);
    StartupPages {
        tabs: vec![SessionTab::new(home, "")],
        active: 0,
        closed_urls: reconciled.closed_urls,
    }
}

impl BrowserApp {
    pub fn browser(&self) -> Option<BrowserLogic<'static>> {
        self.browser.upgrade()
    }

    pub fn webview(&self) -> Option<WebviewLogic<'static>> {
        self.webview.upgrade()
    }

    pub fn tokens(&self) -> Option<Tokens<'static>> {
        self.tokens.upgrade()
    }

    /// Wires every UI callback to the browser. The engine itself is created later,
    /// from [`Self::on_rendering_notifier`], once the GPU device exists.
    pub fn install<'a>(
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        cli_args: Vec<String>,
        engine_factory: EngineFactory,
    ) -> Rc<Self> {
        let profile = Profile::default_location();
        let settings = profile.as_ref().map(Settings::load).unwrap_or_default();
        let bookmarks = profile.as_ref().map(Bookmarks::load).unwrap_or_default();
        let history = profile.as_ref().map(History::open).unwrap_or_default();
        let favicons = profile.as_ref().map(FaviconCache::open).unwrap_or_default();
        let notes = profile.as_ref().map(NotesStore::load).unwrap_or_default();
        let workspaces = profile.as_ref().map(Workspaces::load).unwrap_or_default();
        let active_workspace_id = workspaces.active_id().to_string();
        let pinned_urls = workspaces.active().pinned_urls();
        let startup = startup_pages(
            &cli_args,
            profile.as_ref(),
            &settings,
            &active_workspace_id,
            &pinned_urls,
        );
        let mut tab_list = TabList::new();
        if !startup.closed_urls.is_empty() {
            tab_list.restore_closed_urls(startup.closed_urls);
        }
        let dark_mode = host.apply_theme(&tokens, &settings);

        let this = Rc::new_cyclic(|weak| Self {
            weak_self: weak.clone(),
            host,
            browser: browser.as_weak(),
            webview: webview.as_weak(),
            tokens: tokens.as_weak(),
            engine_factory,
            engine_init_scheduled: Cell::new(false),
            engine: RefCell::new(None),
            tab_list: RefCell::new(tab_list),
            tabs: Rc::new(VecModel::default()),
            sidebar_pinned_rows: Rc::new(VecModel::default()),
            collapsed_folders: RefCell::new(HashSet::new()),
            workspaces: RefCell::new(workspaces),
            inactive_tabs: RefCell::new(HashMap::new()),
            loaded_workspaces: RefCell::new(HashSet::from([active_workspace_id])),
            workspaces_model: Rc::new(VecModel::default()),
            workspace_query: RefCell::new(String::new()),
            start_tabs: startup.tabs,
            start_active: startup.active,
            lazy_id_counter: Cell::new(1_000_000),
            tab_last_active: RefCell::new(HashMap::new()),
            tab_discard_timeout: resolve_tab_discard_timeout(),
            dark_mode: Cell::new(dark_mode),
            profile,
            settings: RefCell::new(settings),
            bookmarks: RefCell::new(bookmarks),
            history: RefCell::new(history),
            favicons,
            favicon_images: RefCell::new(HashMap::new()),
            notes: RefCell::new(notes),
            dirty_notes: RefCell::new(HashSet::new()),
            note_autosave: slint::Timer::default(),
            autosave: slint::Timer::default(),
            ime: RefCell::new(ImeState::default()),
            dialogs: RefCell::new(Vec::new()),
            popup: RefCell::new(None),
            menu_rows: Rc::new(VecModel::default()),
            last_pointer: Cell::new((0.0, 0.0)),
            file_pickers: RefCell::new(Vec::new()),
            color_picker: RefCell::new(None),
            color_hex_typed: Cell::new(false),
        });

        {
            let weak = Rc::downgrade(&this);
            this.autosave
                .start(slint::TimerMode::Repeated, AUTOSAVE_INTERVAL, move || {
                    if let Some(this) = weak.upgrade() {
                        this.discard_idle_tabs();
                        this.save_all();
                    }
                });
        }

        browser.set_tabs(ModelRc::from(this.tabs.clone()));
        browser.set_sidebar_pinned_rows(ModelRc::from(this.sidebar_pinned_rows.clone()));
        browser.set_workspaces(ModelRc::from(this.workspaces_model.clone()));
        browser.set_menu_rows(ModelRc::from(this.menu_rows.clone()));
        browser.set_settings_system_scheme_available(crate::theme::system_scheme_available());
        this.preload_inactive_workspaces();
        this.sync_workspaces();
        this.sync_settings_ui();
        {
            let this = this.clone();
            browser.on_new_tab(move || this.new_tab());
        }
        {
            let this = this.clone();
            browser.on_close_tab(move |id| this.close_tab(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_select_tab(move |id| this.select_tab(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_toggle_pin_tab(move |id| this.toggle_pin_tab(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_toggle_pin_active_tab(move || this.toggle_pin_active_tab());
        }
        {
            let this = this.clone();
            browser.on_update_tab_meta(move |id, custom_title, note| {
                this.update_tab_meta(id as TabId, custom_title.as_str(), note.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_open_bookmark_popover(move || this.open_bookmark_popover());
        }
        {
            let this = this.clone();
            browser.on_save_bookmark_popover(move |title, note, tags| {
                this.save_bookmark_popover(title.as_str(), note.as_str(), tags.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_remove_bookmark_popover(move || this.remove_bookmark_popover());
        }
        {
            let this = this.clone();
            browser.on_reload_tab(move |id| this.reload_tab(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_duplicate_tab(move |id| this.duplicate_tab(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_close_other_tabs(move |id| this.close_other_tabs(id as TabId));
        }
        {
            let this = this.clone();
            browser.on_reorder_tab(move |from, to| this.reorder_tab(from as TabId, to as TabId));
        }
        {
            let this = this.clone();
            browser.on_move_tab_to_folder(move |id, folder| {
                this.move_tab_to_folder(id as TabId, folder.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_toggle_folder(move |path| this.toggle_folder(path.as_str()));
        }
        {
            let this = this.clone();
            browser.on_create_folder(move |name| this.create_folder(name.as_str()));
        }
        {
            let this = this.clone();
            browser.on_rename_folder(move |path, name| {
                this.rename_folder(path.as_str(), name.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_delete_folder(move |path| this.delete_folder(path.as_str()));
        }
        {
            let this = this.clone();
            browser.on_select_workspace(move |id| this.select_workspace(id.as_str()));
        }
        {
            let this = this.clone();
            browser.on_create_workspace(move |name| this.create_workspace(name.as_str()));
        }
        {
            let this = this.clone();
            browser.on_rename_workspace(move |id, name| {
                this.rename_workspace(id.as_str(), name.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_remove_workspace(move |id| this.remove_workspace(id.as_str()));
        }
        {
            let this = this.clone();
            browser.on_workspace_search_changed(move |query| {
                this.workspace_search_changed(query.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_workspace_search_accept(move |query| {
                this.workspace_search_accept(query.as_str())
            });
        }
        {
            let this = this.clone();
            browser.on_toggle_sidebar(move || this.toggle_sidebar());
        }
        {
            let this = this.clone();
            browser.on_navigate(move |text| this.navigate(text.as_str()));
        }
        {
            let this = this.clone();
            browser.on_address_edited(move |text| this.address_edited(text.as_str()));
        }
        {
            let this = this.clone();
            browser.on_toggle_bookmark(move || this.toggle_bookmark());
        }
        {
            let this = this.clone();
            browser.on_back(move || this.with_web_engine(|engine| engine.go_back()));
        }
        {
            let this = this.clone();
            browser.on_forward(move || this.with_web_engine(|engine| engine.go_forward()));
        }
        {
            let this = this.clone();
            browser.on_reload(move || this.with_web_engine(|engine| engine.reload()));
        }
        {
            let this = this.clone();
            browser.on_shortcut(move |event| this.handle_shortcut(&event));
        }
        {
            let this = this.clone();
            browser.on_dialog_accept(move || this.answer_dialog(true));
        }
        {
            let this = this.clone();
            browser.on_dialog_cancel(move || this.answer_dialog(false));
        }
        {
            let this = this.clone();
            browser.on_menu_activate(move |index| this.menu_activate(index.max(0) as usize));
        }
        {
            let this = this.clone();
            browser.on_menu_dismiss(move || this.menu_dismiss());
        }
        {
            let this = this.clone();
            browser.on_color_picker_accept(move |color| this.answer_color_picker(Some(color)));
        }
        {
            let this = this.clone();
            browser.on_color_picker_cancel(move || this.answer_color_picker(None));
        }
        {
            let this = this.clone();
            browser.on_color_picker_color_changed(move |color| {
                this.color_picker_color_changed(color)
            });
        }
        {
            let this = this.clone();
            browser.on_color_picker_hex_edited(move |text| this.color_picker_hex_edited(&text));
        }
        {
            let this = this.clone();
            browser.on_find_changed(move |text| this.find_search(text.as_str()));
        }
        {
            let this = this.clone();
            browser.on_find_next(move || this.find_step(true));
        }
        {
            let this = this.clone();
            browser.on_find_previous(move || this.find_step(false));
        }
        {
            let this = this.clone();
            browser.on_find_close(move || this.close_find());
        }
        {
            let this = this.clone();
            browser.on_reset_zoom(move || this.zoom_by(|_| zoom::DEFAULT));
        }
        {
            let this = this.clone();
            browser.on_open_settings(move || this.open_internal_page(InternalPage::Settings));
        }
        {
            let this = this.clone();
            browser.on_set_home_url(move |url| this.set_home_url(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_search_url(move |url| this.set_search_url(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_select_search_preset(move |index| {
                if index >= 0 {
                    this.select_search_preset(index as usize);
                }
            });
        }
        {
            let this = this.clone();
            browser.on_set_restore_session(move |restore| this.set_restore_session(restore));
        }
        {
            let this = this.clone();
            browser.on_set_remote_debugging(move |enabled| this.set_remote_debugging(enabled));
        }
        {
            let this = this.clone();
            browser.on_set_theme_scheme(move |scheme| this.set_theme_scheme(scheme.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_theme_variant(move |variant| this.set_theme_variant(variant.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_accent_color(move |color| this.set_accent_color(color.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_corner_radius(move |radius| this.set_corner_radius(radius.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_border_width(move |width| this.set_border_width(width.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_ui_scale(move |scale| this.set_ui_scale(scale.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_animation_speed(move |speed| this.set_animation_speed(speed.as_str()));
        }
        {
            let this = this.clone();
            browser.on_set_tab_bar_layout(move |layout| this.set_tab_bar_layout(layout.as_str()));
        }
        {
            let this = this.clone();
            browser.on_reset_appearance(move || this.reset_appearance());
        }
        {
            let this = this.clone();
            browser.on_clear_history(move || this.clear_history());
        }
        {
            let this = this.clone();
            browser.on_clear_bookmarks(move || this.clear_bookmarks());
        }
        {
            let this = this.clone();
            browser.on_clear_browsing_data(move || this.clear_browsing_data());
        }
        {
            let this = this.clone();
            browser.on_open_bookmarks(move || this.open_internal_page(InternalPage::Bookmarks));
        }
        {
            let this = this.clone();
            browser.on_filter_bookmarks(move |query| this.filter_bookmarks(query.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_bookmark(move |url| this.open_bookmark(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_bookmark_new_tab(move |url| this.open_bookmark_new_tab(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_remove_bookmark(move |url| this.remove_bookmark(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_history(move || this.open_internal_page(InternalPage::History));
        }
        {
            let this = this.clone();
            browser.on_filter_history(move |query| this.filter_history(query.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_history_item(move |url| this.open_history_item(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_history_new_tab(move |url| this.open_history_new_tab(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_remove_history_item(move |url| this.remove_history_item(url.as_str()));
        }
        {
            let this = this.clone();
            browser.on_clear_all_history(move || this.clear_all_history());
        }
        {
            let this = this.clone();
            browser.on_open_notes(move || this.open_internal_page(InternalPage::Notes));
        }
        {
            let this = this.clone();
            browser.on_create_note(move || this.create_and_open_note());
        }
        {
            let this = this.clone();
            browser.on_filter_notes(move |query| this.populate_notes(query.as_str()));
        }
        {
            let this = this.clone();
            browser.on_open_note(move |id| this.open_note_by_id(id.as_str(), false));
        }
        {
            let this = this.clone();
            browser.on_open_note_new_tab(move |id| this.open_note_by_id(id.as_str(), true));
        }
        {
            let this = this.clone();
            browser.on_delete_note(move |id| this.delete_note_by_id(id.as_str()));
        }
        {
            let this = this.clone();
            browser.on_edit_note_title(move |title| this.edit_active_note(Some(title.to_string()), None));
        }
        {
            let this = this.clone();
            browser.on_edit_note_body(move |body| this.edit_active_note(None, Some(body.to_string())));
        }
        {
            let this = this.clone();
            browser.on_delete_active_note(move || this.delete_active_note());
        }

        {
            let this = this.clone();
            webview.on_theme(move |_scheme| {
                let needs_os_refresh = {
                    let s = this.settings.borrow();
                    s.theme_scheme == "system" || s.accent_color == "system"
                };
                if needs_os_refresh {
                    this.apply_current_theme();
                }
            });
        }
        {
            let this = this.clone();
            // The size arrives in physical pixels (`physical-length` in the .slint).
            webview.on_resize(move |width, height| {
                let scale = this.scale_factor();
                this.with_engine(|engine| engine.resize(width, height, scale));
            });
        }
        {
            let this = this.clone();
            webview.on_wheel(move |event, x, y| {
                this.with_engine(|engine| engine.handle_wheel(&event, x, y));
            });
        }
        {
            let this = this.clone();
            webview.on_pointer(move |event, x, y| {
                this.last_pointer.set((x, y));
                this.with_engine(|engine| engine.handle_pointer(&event, x, y));
            });
        }
        {
            let this = this.clone();
            webview.on_key_event(move |event, is_pressed| {
                this.with_engine(|engine| engine.handle_key_event(&event, is_pressed));
            });
        }
        {
            let this = this.clone();
            webview.on_ime_preedit(move |text| this.ime_preedit(text.as_str()));
        }
        {
            let this = this.clone();
            webview.on_ime_commit(move |text| this.ime_commit(text.as_str()));
        }

        this
    }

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
    fn init_engine(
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
            dark_mode: self.dark_mode.get(),
            remote_debugging: self.settings.borrow().remote_debugging,
        };
        let engine = (self.engine_factory)(
            config,
            Box::new(move |event| {
                if let Some(this) = weak.upgrade() {
                    this.handle_event(event);
                }
            }),
        );
        match engine {
            Ok(engine) => *self.engine.borrow_mut() = Some(engine),
            Err(err) => {
                eprintln!("nitium: Failed to initialize web engine: {err}");
                return;
            }
        }
        trace_startup("ServoBrowser::new done");

        if self.start_tabs.is_empty() {
            self.new_tab();
        } else {
            let active_idx = self.start_active.min(self.start_tabs.len() - 1);
            let mut active_tab_id = None;
            let active_ws_id = self.workspaces.borrow().active_id().to_string();
            for (index, tab) in self.start_tabs.iter().enumerate() {
                let (meta_title, meta_note) = self.resolve_restored_tab_meta(&active_ws_id, tab);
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
                            self.push_lazy_pinned_tab_row(lazy_id, &tab.url, &title, home_url);
                        } else {
                            self.push_lazy_tab_row(lazy_id, &tab.url, &title);
                        }
                        if meta_title.is_some() || meta_note.is_some() {
                            self.tab_list
                                .borrow_mut()
                                .set_tab_meta(lazy_id, meta_title, meta_note);
                        }
                        active_tab_id = Some(lazy_id);
                    } else {
                        let live_id = self
                            .engine
                            .borrow()
                            .as_ref()
                            .map(|e| e.open_tab(&tab.url, false));
                        if let Some(id) = live_id {
                            if let Some(home_url) = tab.pinned_home_url.as_deref() {
                                self.push_pinned_tab_row(id, &tab.url, home_url);
                            } else {
                                self.push_tab_row(id, &tab.url);
                            }
                            if !tab.title.is_empty() {
                                self.update_row(id, |entry| entry.title = tab.title.clone());
                            }
                            if meta_title.is_some() || meta_note.is_some() {
                                self.tab_list
                                    .borrow_mut()
                                    .set_tab_meta(id, meta_title, meta_note);
                            }
                            active_tab_id = Some(id);
                        }
                    }
                } else {
                    let lazy_id = self.next_lazy_id();
                    if let Some(home_url) = tab.pinned_home_url.as_deref() {
                        self.push_lazy_pinned_tab_row(lazy_id, &tab.url, &tab.title, home_url);
                    } else {
                        self.push_lazy_tab_row(lazy_id, &tab.url, &tab.title);
                    }
                    if meta_title.is_some() || meta_note.is_some() {
                        self.tab_list
                            .borrow_mut()
                            .set_tab_meta(lazy_id, meta_title, meta_note);
                    }
                }
            }
            self.rebuild_tabs_model();
            if let Some(id) = active_tab_id {
                self.select_tab(id);
            }
        }
        self.sync_workspaces();
        trace_startup("first tab opened");
    }

    /// Writes the open-tabs session to the profile. Called periodically and
    /// on exit; history and bookmarks are saved the moment they change.
    pub fn save_all(&self) {
        self.flush_dirty_notes();
        self.save_session();
    }

    /// Saves the current workspace's open-tabs session to the profile once the engine has started.
    fn save_session(&self) {
        let Some(profile) = &self.profile else {
            return;
        };
        // Without an engine no tab was ever opened; saving would wipe the last session.
        if self.engine.borrow().is_some() {
            let workspace_id = self.workspaces.borrow().active_id().to_string();
            let session = self.tab_list.borrow().to_session_for(&workspace_id);
            if let Err(err) = session.save(profile) {
                eprintln!("nitium: cannot save session: {err}");
            }
        }
    }

    fn save_inactive_session(&self, workspace_id: &str) {
        let Some(profile) = &self.profile else {
            return;
        };
        if self.engine.borrow().is_some()
            && let Some(list) = self.inactive_tabs.borrow().get(workspace_id)
        {
            let session = list.to_session_for(workspace_id);
            if let Err(err) = session.save(profile) {
                eprintln!("nitium: cannot save session: {err}");
            }
        }
    }

    // -- Engine events ------------------------------------------------------

    fn handle_event(&self, event: BrowserEvent) {
        match event {
            BrowserEvent::Frame(image) => {
                if let Some(w) = self.webview() {
                    w.set_web_content(image);
                }
                self.host.request_redraw();
            }
            BrowserEvent::TabOpened { tab } => {
                // Opened by a page: its URL is not known yet, but it is not for typing into.
                self.push_tab_row(tab, BLANK_URL);
                self.show_tab(tab, false);
                self.sync_workspaces();
                self.save_session();
            }
            BrowserEvent::TabClosed { tab } => self.close_tab(tab),
            BrowserEvent::Url { tab, url } => {
                // A different page has no use for the previous page's search results.
                let active_info = self.tab_list.borrow().get(tab).map(|entry| {
                    let navigated = entry.active
                        && input::without_fragment(&entry.url) != input::without_fragment(&url);
                    let changed = entry.url != url;
                    (navigated, changed)
                });
                let (navigated, url_changed, inactive_ws_id) = match active_info {
                    Some((navigated, changed)) => (navigated, changed, None),
                    None => self
                        .inactive_tabs
                        .borrow()
                        .iter()
                        .find_map(|(ws_id, list)| {
                            list.get(tab)
                                .map(|entry| (false, entry.url != url, Some(ws_id.clone())))
                        })
                        .unwrap_or((false, false, None)),
                };
                if navigated {
                    self.close_find();
                }
                self.history.borrow_mut().record_visit(&url, unix_now());
                let is_web = input::is_web_url(&url);
                self.update_row(tab, |entry| entry.url = url);
                if url_changed && is_web {
                    match inactive_ws_id {
                        Some(ws_id) => self.save_inactive_session(&ws_id),
                        None => self.save_session(),
                    }
                }
            }
            BrowserEvent::Title { tab, title } => {
                let title = title.unwrap_or_default();
                let current_url = self
                    .tab_list
                    .borrow()
                    .get(tab)
                    .map(|entry| entry.url.clone())
                    .or_else(|| {
                        self.inactive_tabs
                            .borrow()
                            .values()
                            .find_map(|list| list.get(tab).map(|entry| entry.url.clone()))
                    });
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

    // -- Tabs ---------------------------------------------------------------

    fn new_tab(&self) {
        self.open_tab(BLANK_URL, true);
    }

    /// Opens `url` (already resolved to an absolute URL) in a new tab.
    fn open_tab(&self, url: &str, activate: bool) {
        if let Some(page) = InternalPage::from_url(url) {
            if activate {
                self.open_internal_page(page);
            } else {
                let id = self.next_lazy_id();
                self.push_lazy_tab_row(id, page.url(), page.title());
                self.sync_workspaces();
                self.save_session();
            }
            return;
        }
        if let Some(note_id) = input::parse_note_id(url) {
            let note_url = input::note_url(note_id);
            let title = self
                .notes
                .borrow_mut()
                .get_or_create(note_id, self.profile.as_ref(), unix_now())
                .map(|n| n.display_title().to_string())
                .unwrap_or_else(|| notes::UNTITLED_NOTE_TITLE.to_string());
            let id = self.next_lazy_id();
            self.push_lazy_tab_row(id, &note_url, &title);
            self.sync_workspaces();
            if activate {
                self.select_tab(id);
            } else {
                self.save_session();
            }
            return;
        }
        let Some(tab) = self.engine.borrow().as_ref().map(|e| e.open_tab(url, false)) else {
            return;
        };
        let is_only_tab = self.push_tab_row(tab, url) == 1;
        self.sync_workspaces();
        if activate || is_only_tab {
            self.select_tab(tab);
        } else {
            self.save_session();
        }
    }

    /// Switches to an existing tab for `page`, or opens a new internal tab for it.
    fn open_internal_page(&self, page: InternalPage) {
        if let Some(existing_id) = self.tab_list.borrow().find_internal_page(page) {
            self.select_tab(existing_id);
            return;
        }
        self.reset_internal_page_ephemeral_ui(page);
        let id = self.next_lazy_id();
        self.push_lazy_tab_row(id, page.url(), page.title());
        self.sync_workspaces();
        self.select_tab(id);
    }

    fn reset_internal_page_ephemeral_ui(&self, page: InternalPage) {
        if let Some(browser) = self.browser() {
            match page {
                InternalPage::Settings => browser.set_settings_status(SharedString::new()),
                InternalPage::Bookmarks => browser.set_bookmarks_filter(SharedString::new()),
                InternalPage::History => browser.set_history_filter(SharedString::new()),
                InternalPage::Notes => browser.set_notes_filter(SharedString::new()),
            }
        }
    }

    fn next_lazy_id(&self) -> TabId {
        let id = self.lazy_id_counter.get();
        self.lazy_id_counter.set(id + 1);
        id
    }

    fn push_tab_row(&self, tab: TabId, url: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        list.push(tab, url);
        let entry = list.get(tab).expect("just pushed");
        self.tabs.push(self.to_tab_info(entry));
        list.len()
    }

    fn push_lazy_tab_row(&self, tab: TabId, url: &str, title: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        list.push_lazy(tab, url, title);
        let entry = list.get(tab).expect("just pushed");
        self.tabs.push(self.to_tab_info(entry));
        list.len()
    }

    fn push_pinned_tab_row(&self, tab: TabId, url: &str, home_url: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        let index = list.push_pinned(tab, url, home_url);
        let entry = &list.entries()[index];
        self.tabs.insert(index, self.to_tab_info(entry));
        list.len()
    }

    fn push_lazy_pinned_tab_row(
        &self,
        tab: TabId,
        url: &str,
        title: &str,
        home_url: &str,
    ) -> usize {
        let mut list = self.tab_list.borrow_mut();
        let index = list.push_lazy_pinned(tab, url, title, home_url);
        let entry = &list.entries()[index];
        self.tabs.insert(index, self.to_tab_info(entry));
        list.len()
    }

    fn rebuild_tabs_model(&self) {
        let rows: Vec<TabInfo> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .map(|e| self.to_tab_info(e))
            .collect();
        self.tabs.set_vec(rows);
        self.rebuild_sidebar_pinned_rows();
    }

    fn rebuild_sidebar_pinned_rows(&self) {
        let (ws_id, tree) = {
            let ws = self.workspaces.borrow();
            (ws.active_id().to_string(), ws.active().pinned_tree_entries())
        };
        let collapsed = self.collapsed_folders.borrow();
        let list = self.tab_list.borrow();

        let is_ancestor_collapsed = |path: &str| -> bool {
            let mut acc = String::new();
            for seg in path.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                if collapsed.contains(&format!("{ws_id}:{acc}")) {
                    return true;
                }
            }
            false
        };

        let mut rows = Vec::new();
        let mut matched_ids = HashSet::new();

        for item in tree {
            match item {
                PinnedTreeEntry::Folder { path, name, depth } => {
                    // Hide nested subfolders if any parent folder is collapsed.
                    if let Some((parent, _)) = path.rsplit_once('/')
                        && is_ancestor_collapsed(parent)
                    {
                        continue;
                    }
                    let is_collapsed = collapsed.contains(&format!("{ws_id}:{path}"));
                    rows.push(SidebarPinnedRow {
                        is_folder: true,
                        depth: depth as i32,
                        folder_path: path.into(),
                        folder_name: name.into(),
                        collapsed: is_collapsed,
                        tab: TabInfo::default(),
                    });
                }
                PinnedTreeEntry::Bookmark {
                    url,
                    folder_path,
                    depth,
                } => {
                    let Some(entry) = list.entries().iter().find(|e| {
                        e.pinned_home_url
                            .as_deref()
                            .map(input::without_fragment)
                            == Some(url.as_str())
                    }) else {
                        continue;
                    };
                    matched_ids.insert(entry.id);
                    if let Some(fp) = folder_path.as_deref()
                        && is_ancestor_collapsed(fp)
                    {
                        continue;
                    }
                    rows.push(SidebarPinnedRow {
                        is_folder: false,
                        depth: depth as i32,
                        folder_path: folder_path.unwrap_or_default().into(),
                        folder_name: SharedString::new(),
                        collapsed: false,
                        tab: self.to_tab_info(entry),
                    });
                }
            }
        }

        // Include any pinned tab not yet represented in the workspace tree at depth 0.
        for entry in list.entries().iter().filter(|e| e.is_pinned()) {
            if !matched_ids.contains(&entry.id) {
                rows.push(SidebarPinnedRow {
                    is_folder: false,
                    depth: 0,
                    folder_path: SharedString::new(),
                    folder_name: SharedString::new(),
                    collapsed: false,
                    tab: self.to_tab_info(entry),
                });
            }
        }

        self.sidebar_pinned_rows.set_vec(rows);
    }

    fn select_tab(&self, tab: TabId) {
        let entry = self.tab_list.borrow().get(tab).cloned();
        let Some(entry) = entry else {
            return;
        };
        let active_changed = !entry.active;
        if input::is_internal_url(&entry.url) {
            self.show_tab(tab, false);
            if active_changed {
                self.save_session();
            }
            return;
        }
        let actual_id = if !entry.loaded {
            let live_id = self
                .engine
                .borrow()
                .as_ref()
                .map(|e| e.open_tab(&entry.url, false));
            if let Some(live_id) = live_id {
                let mut list = self.tab_list.borrow_mut();
                list.replace_id(tab, live_id);
                list.mark_loaded(live_id);
                drop(list);
                for i in 0..self.tabs.row_count() {
                    let mut row = self.tabs.row_data(i).expect("row in range");
                    if row.id == tab as i32 {
                        row.id = live_id as i32;
                        self.tabs.set_row_data(i, row);
                        break;
                    }
                }
                self.rebuild_sidebar_pinned_rows();
                live_id
            } else {
                tab
            }
        } else {
            tab
        };
        self.show_tab(actual_id, true);
        if active_changed {
            self.save_session();
        }
    }

    /// Brings `tab` to the front. A blank tab gets the address bar's focus only when
    /// `address_if_blank` (tabs the user opened); any other tab focuses the page.
    fn show_tab(&self, tab: TabId, address_if_blank: bool) {
        self.flush_dirty_notes();
        // Per-page state of the tab being left must not leak into the next one.
        self.close_find();
        self.dismiss_popup();
        self.show_tooltip(None);
        self.set_ime_field(None);
        if let Some(w) = self.webview() {
            w.set_cursor("default".into());
        }

        let prev_active = self.tab_list.borrow().active().map(|t| t.id);
        let Some(index) = self.tab_list.borrow_mut().select(tab) else {
            return;
        };
        {
            let now = Instant::now();
            let mut last = self.tab_last_active.borrow_mut();
            if let Some(prev) = prev_active {
                last.insert(prev, now);
            }
            last.insert(tab, now);
        }
        let (internal_page, note_id) = {
            let list = self.tab_list.borrow();
            let url = list.get(tab).map(|e| e.url.as_str()).unwrap_or("");
            (
                InternalPage::from_url(url),
                input::parse_note_id(url).map(str::to_string),
            )
        };

        for i in 0..self.tabs.row_count() {
            let mut row = self.tabs.row_data(i).expect("row in range");
            let active = i == index;
            if row.active != active {
                row.active = active;
                self.tabs.set_row_data(i, row);
            }
        }
        self.rebuild_sidebar_pinned_rows();
        self.clear_suggestions();

        if let Some(page) = internal_page {
            if let Some(browser) = self.browser() {
                browser.set_active_page(page.id().into());
                match page {
                    InternalPage::Settings => self.sync_settings_ui(),
                    InternalPage::Bookmarks => {
                        let filter = browser.get_bookmarks_filter();
                        self.populate_bookmarks(filter.as_str());
                    }
                    InternalPage::History => {
                        let filter = browser.get_history_filter();
                        self.populate_history(filter.as_str());
                    }
                    InternalPage::Notes => {
                        let filter = browser.get_notes_filter();
                        self.populate_notes(filter.as_str());
                    }
                }
            }
            self.sync_active(true);
            self.refresh_dialog();
            if let Some(browser) = self.browser() {
                browser.invoke_focus_content();
            }
            return;
        }

        if let Some(note_id) = note_id {
            self.sync_note_editor_ui(&note_id);
            self.sync_active(true);
            self.refresh_dialog();
            return;
        }

        if let Some(browser) = self.browser() {
            browser.set_active_page(SharedString::new());
        }
        self.with_engine(|engine| engine.activate_tab(tab));
        self.sync_active(true);
        self.refresh_dialog();

        let row = self.tabs.row_data(index).expect("row in range");
        if let Some(browser) = self.browser() {
            if address_if_blank && input::display_url(row.url.as_str()).is_empty() {
                browser.invoke_focus_address();
            } else {
                browser.invoke_focus_content();
            }
        }
    }

    /// Unloads background unpinned tabs that have been inactive longer than
    /// `tab_discard_timeout`, converting them back into lazy tabs to free Chromium
    /// renderer memory. They reload transparently when selected again.
    fn discard_idle_tabs(&self) {
        let Some(timeout) = self.tab_discard_timeout else {
            return;
        };
        let now = Instant::now();

        // 1. Collect eligible loaded background tabs in the active workspace.
        let active_candidates: Vec<TabId> = {
            let last = self.tab_last_active.borrow();
            self.tab_list
                .borrow()
                .entries()
                .iter()
                .filter(|t| t.loaded && !t.active && !t.is_pinned() && !t.url.is_empty())
                .filter(|t| {
                    last.get(&t.id)
                        .is_some_and(|seen| now.duration_since(*seen) >= timeout)
                })
                .map(|t| t.id)
                .collect()
        };
        for old_id in active_candidates {
            let lazy_id = self.next_lazy_id();
            let discarded_idx = self.tab_list.borrow_mut().discard_to_lazy(old_id, lazy_id);
            if let Some(idx) = discarded_idx {
                self.discard_tab_controls(old_id);
                self.with_engine(|engine| engine.close_tab(old_id));
                if let Some(mut row) = self.tabs.row_data(idx) {
                    row.id = lazy_id as i32;
                    row.loading = false;
                    self.tabs.set_row_data(idx, row);
                }
            }
        }

        // 2. Also discard eligible loaded tabs living in inactive workspaces.
        let inactive_candidates: Vec<(String, TabId)> = {
            let last = self.tab_last_active.borrow();
            let inactive = self.inactive_tabs.borrow();
            inactive
                .iter()
                .flat_map(|(ws_id, list)| {
                    list.entries()
                        .iter()
                        .filter(|t| t.loaded && !t.is_pinned() && !t.url.is_empty())
                        .filter(|t| {
                            last.get(&t.id)
                                .is_some_and(|seen| now.duration_since(*seen) >= timeout)
                        })
                        .map(move |t| (ws_id.clone(), t.id))
                })
                .collect()
        };
        for (ws_id, old_id) in inactive_candidates {
            let lazy_id = self.next_lazy_id();
            let discarded = self
                .inactive_tabs
                .borrow_mut()
                .get_mut(&ws_id)
                .and_then(|list| {
                    // Inactive workspace tabs may still have `active = true` as their remembered
                    // selection; clear `active` temporarily so `discard_to_lazy` can unload them,
                    // then restore the active marker on the lazy tab.
                    let was_active = list.get(old_id).is_some_and(|t| t.active);
                    if was_active {
                        list.update(old_id, |t| t.active = false);
                    }
                    let idx = list.discard_to_lazy(old_id, lazy_id);
                    if was_active && idx.is_some() {
                        list.update(lazy_id, |t| t.active = true);
                    }
                    idx
                })
                .is_some();
            if discarded {
                self.discard_tab_controls(old_id);
                self.with_engine(|engine| engine.close_tab(old_id));
            }
        }
    }

    fn discard_tab_controls(&self, tab: TabId) {
        self.tab_last_active.borrow_mut().remove(&tab);
        // Questions from a closed/detached page can no longer be answered; dropping them dismisses them.
        self.dialogs
            .borrow_mut()
            .retain(|(owner, _)| *owner != DialogOwner::Tab(tab));
        self.file_pickers.borrow_mut().retain(|(owner, _)| *owner != tab);
        let asked_by_tab = self
            .color_picker
            .borrow()
            .as_ref()
            .is_some_and(|(owner, _)| *owner == tab);
        if asked_by_tab {
            self.answer_color_picker(None);
        }
    }

    fn close_tab(&self, tab: TabId) {
        let snapshot = {
            let list = self.tab_list.borrow();
            list.index_of(tab).map(|index| {
                let entry = &list.entries()[index];
                (index, entry.loaded, entry.active)
            })
        };
        let Some((index, is_loaded, was_active)) = snapshot else {
            self.close_inactive_tab(tab);
            return;
        };
        let outcome = self.tab_list.borrow_mut().close(tab);

        match outcome {
            CloseOutcome::NotFound => {}
            CloseOutcome::ResetPinned { id, home_url } => {
                if is_loaded {
                    if was_active {
                        self.close_find();
                        self.with_engine(|engine| engine.load_url(&home_url));
                    } else {
                        let prev_active = self.active_tab_id().filter(|&prev| {
                            self.tab_list.borrow().get(prev).is_some_and(|e| e.loaded)
                        });
                        self.with_engine(|engine| {
                            engine.activate_tab(id);
                            engine.load_url(&home_url);
                            if let Some(prev) = prev_active {
                                engine.activate_tab(prev);
                            }
                        });
                    }
                }
                self.update_row(id, |entry| entry.url = home_url);
                if was_active {
                    self.sync_active(true);
                }
                self.save_session();
                self.focus_page();
            }
            CloseOutcome::PinnedAtHome(_) => {
                self.focus_page();
            }
            CloseOutcome::LastClosed | CloseOutcome::StayedActive | CloseOutcome::SelectNext(_) => {
                self.discard_tab_controls(tab);
                if is_loaded {
                    self.with_engine(|engine| engine.close_tab(tab));
                }
                self.tabs.remove(index);
                self.sync_workspaces();

                match outcome {
                    CloseOutcome::LastClosed => {
                        self.save_session();
                        let _ = slint::quit_event_loop();
                    }
                    CloseOutcome::StayedActive => {
                        self.save_session();
                        self.focus_page();
                    }
                    CloseOutcome::SelectNext(next_id) => {
                        self.select_tab(next_id);
                    }
                    CloseOutcome::NotFound
                    | CloseOutcome::ResetPinned { .. }
                    | CloseOutcome::PinnedAtHome(_) => unreachable!(),
                }
            }
        }
    }

    fn close_inactive_tab(&self, tab: TabId) {
        let closed = {
            let mut inactive = self.inactive_tabs.borrow_mut();
            let Some((ws_id, list)) = inactive
                .iter_mut()
                .find(|(_, list)| list.index_of(tab).is_some())
                .map(|(id, list)| (id.clone(), list))
            else {
                return;
            };
            let is_loaded = list.is_loaded(tab);
            let outcome = list.close(tab);
            match outcome {
                CloseOutcome::NotFound | CloseOutcome::PinnedAtHome(_) => None,
                CloseOutcome::ResetPinned { home_url, .. } => {
                    if !is_loaded {
                        list.update(tab, |entry| entry.url = home_url);
                    }
                    Some((ws_id, false, false))
                }
                CloseOutcome::LastClosed
                | CloseOutcome::StayedActive
                | CloseOutcome::SelectNext(_) => {
                    if let CloseOutcome::SelectNext(next_id) = outcome {
                        list.select(next_id);
                    }
                    Some((ws_id, is_loaded, true))
                }
            }
        };
        let Some((ws_id, is_loaded, removed)) = closed else {
            return;
        };
        if removed {
            self.discard_tab_controls(tab);
            if is_loaded {
                self.with_engine(|engine| engine.close_tab(tab));
            }
            self.sync_workspaces();
        }
        self.save_inactive_session(&ws_id);
    }

    fn toggle_pin_tab(&self, tab: TabId) {
        let old_home_url = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|entry| entry.pinned_home_url.clone());
        let Some(outcome) = self.tab_list.borrow_mut().toggle_pin(tab) else {
            return;
        };
        let home_url_change = match outcome {
            PinOutcome::Pinned { .. } => self
                .tab_list
                .borrow()
                .get(tab)
                .and_then(|entry| entry.pinned_home_url.clone())
                .map(|url| (true, url)),
            PinOutcome::Unpinned { .. } => old_home_url.map(|url| (false, url)),
        };
        if let Some((pinned, home_url)) = home_url_change {
            let (custom_title, note) = self
                .tab_list
                .borrow()
                .get(tab)
                .map(|entry| (entry.custom_title.clone(), entry.note.clone()))
                .unwrap_or((None, None));
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    if pinned {
                        ws.add_pinned_with_meta(&home_url, custom_title, note);
                    } else {
                        ws.remove_pinned(&home_url);
                    }
                }
                active_id
            };
            self.save_workspace_file(&active_id);
        }
        self.rebuild_tabs_model();
        self.sync_active(false);
        self.save_session();
    }

    fn toggle_pin_active_tab(&self) {
        if let Some(id) = self.active_tab_id() {
            self.toggle_pin_tab(id);
        }
    }

    fn update_tab_meta(&self, tab: TabId, custom_title: &str, note: &str) {
        let title_opt = Some(custom_title.trim().to_string()).filter(|s| !s.is_empty());
        let note_opt = Some(note.trim().to_string()).filter(|s| !s.is_empty());
        if !self
            .tab_list
            .borrow_mut()
            .set_tab_meta(tab, title_opt.clone(), note_opt.clone())
        {
            return;
        }
        let pinned_home = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|e| e.pinned_home_url.clone());
        if let Some(home_url) = pinned_home {
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.set_pinned_meta(&home_url, title_opt, note_opt);
                }
                active_id
            };
            self.save_workspace_file(&active_id);
        }
        self.rebuild_tabs_model();
        self.sync_active(false);
        self.save_session();
    }

    fn reload_tab(&self, tab: TabId) {
        if self.active_tab_id() != Some(tab) {
            self.select_tab(tab);
        }
        self.with_web_engine(|engine| engine.reload());
    }

    fn duplicate_tab(&self, tab: TabId) {
        let Some(url) = self
            .tab_list
            .borrow()
            .get(tab)
            .map(|entry| entry.url.clone())
        else {
            return;
        };
        if let Some(note_id) = nitium_core::input::parse_note_id(&url) {
            self.open_note_by_id(note_id, true);
        } else if let Some(page) = InternalPage::from_url(&url) {
            self.open_internal_page(page);
        } else {
            self.open_tab(&url, true);
        }
    }

    fn close_other_tabs(&self, keep: TabId) {
        let to_close: Vec<TabId> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .filter(|e| e.id != keep && !e.is_pinned())
            .map(|e| e.id)
            .collect();
        if to_close.is_empty() {
            return;
        }
        if self.active_tab_id() != Some(keep) {
            self.select_tab(keep);
        }
        for id in to_close {
            self.close_tab(id);
        }
    }

    fn toggle_folder(&self, folder_path: &str) {
        let ws_id = self.workspaces.borrow().active_id().to_string();
        let key = format!("{ws_id}:{folder_path}");
        {
            let mut collapsed = self.collapsed_folders.borrow_mut();
            if !collapsed.remove(&key) {
                collapsed.insert(key);
            }
        }
        self.rebuild_sidebar_pinned_rows();
    }

    fn create_folder(&self, name: &str) {
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            if let Some(ws) = workspaces.get_mut(&active_id) {
                ws.create_folder(name);
            }
            active_id
        };
        self.save_workspace_file(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    fn rename_folder(&self, folder_path: &str, new_name: &str) {
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.rename_folder(folder_path, new_name));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_file(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    fn delete_folder(&self, folder_path: &str) {
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.delete_folder(folder_path));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_file(&active_id);
        self.rebuild_tabs_model();
    }

    fn move_tab_to_folder(&self, tab: TabId, folder_path: &str) {
        // If an unpinned tab is dropped onto a folder, pin it first so it lives in the workspace.
        let already_pinned = self
            .tab_list
            .borrow()
            .get(tab)
            .is_some_and(TabEntry::is_pinned);
        if !already_pinned {
            self.toggle_pin_tab(tab);
        }
        let Some(home_url) = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|e| e.pinned_home_url.clone())
        else {
            return;
        };
        let target = if folder_path.trim().is_empty() {
            None
        } else {
            Some(folder_path)
        };
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            if let Some(ws) = workspaces.get_mut(&active_id) {
                ws.move_pinned_to_folder(&home_url, target);
            }
            active_id
        };
        // Expand destination folder so the moved tab is immediately visible.
        if let Some(fp) = target {
            self.collapsed_folders
                .borrow_mut()
                .remove(&format!("{active_id}:{fp}"));
        }
        self.save_workspace_file(&active_id);
        self.rebuild_tabs_model();
        self.save_session();
    }

    fn reorder_tab(&self, dragged: TabId, target: TabId) {
        if dragged == target {
            return;
        }
        let info = {
            let list = self.tab_list.borrow();
            let src = list.get(dragged);
            let dst = list.get(target);
            match (src, dst) {
                (Some(s), Some(d)) => Some((
                    s.is_pinned(),
                    s.pinned_home_url.clone(),
                    d.is_pinned(),
                    d.pinned_home_url.clone(),
                )),
                _ => None,
            }
        };
        let Some((src_pinned, mut src_home, dst_pinned, dst_home)) = info else {
            return;
        };

        // Dragging an unpinned tab onto a pinned tab pins it and places it there.
        if !src_pinned && dst_pinned {
            self.toggle_pin_tab(dragged);
            src_home = self
                .tab_list
                .borrow()
                .get(dragged)
                .and_then(|e| e.pinned_home_url.clone());
        } else if src_pinned && !dst_pinned {
            // Dragging a pinned tab onto the unpinned area unpins it.
            self.toggle_pin_tab(dragged);
        }

        let moved = self.tab_list.borrow_mut().move_tab(dragged, target);
        if dst_pinned
            && let (Some(sh), Some(dh)) = (src_home.as_deref(), dst_home.as_deref())
        {
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.reorder_pinned(sh, dh);
                }
                active_id
            };
            self.save_workspace_file(&active_id);
            self.rebuild_tabs_model();
            self.save_session();
            return;
        }
        if moved {
            self.rebuild_tabs_model();
            self.save_session();
        }
    }

    // -- Workspaces ---------------------------------------------------------

    fn sync_workspaces(&self) {
        let workspaces = self.workspaces.borrow();
        let active_id = workspaces.active_id();
        let active_name = workspaces.active().name.as_str();
        let active_count = self.tab_list.borrow().len();
        let inactive = self.inactive_tabs.borrow();
        let query = self.workspace_query.borrow().trim().to_lowercase();

        let rows: Vec<WorkspaceInfo> = workspaces
            .list()
            .iter()
            .filter(|ws| {
                query.is_empty()
                    || ws.name.to_lowercase().contains(&query)
                    || ws.id.to_lowercase().contains(&query)
            })
            .map(|ws| {
                let is_active = ws.id == active_id;
                let tab_count = if is_active {
                    active_count
                } else {
                    inactive.get(&ws.id).map_or(0, TabList::len)
                };
                WorkspaceInfo {
                    id: ws.id.as_str().into(),
                    name: ws.name.as_str().into(),
                    active: is_active,
                    tab_count: tab_count as i32,
                }
            })
            .collect();
        self.workspaces_model.set_vec(rows);

        if let Some(browser) = self.browser() {
            browser.set_active_workspace_id(active_id.into());
            browser.set_active_workspace_name(active_name.into());
        }
    }

    fn activate_current_workspace_tab(&self) {
        self.rebuild_tabs_model();
        if self.tab_list.borrow().is_empty() {
            self.open_tab(BLANK_URL, true);
            return;
        }
        let target_id = {
            let list = self.tab_list.borrow();
            list.active_id().or_else(|| list.id_at(0))
        };
        if let Some(target_id) = target_id {
            let needs_load = self
                .tab_list
                .borrow()
                .get(target_id)
                .is_some_and(|e| !e.loaded && !input::is_internal_url(&e.url));
            if needs_load {
                self.select_tab(target_id);
            } else {
                self.show_tab(target_id, false);
            }
        }
    }

    fn save_workspace_file(&self, id: &str) {
        if let Some(profile) = &self.profile
            && let Err(err) = self.workspaces.borrow().save_workspace(profile, id)
        {
            eprintln!("nitium: cannot save workspace {id}: {err}");
        }
    }

    fn touch_workspace_mru(&self, id: &str) {
        if let Some(profile) = &self.profile
            && let Err(err) = nitium_core::session::touch_workspace_used(profile, id)
        {
            eprintln!("nitium: cannot update workspace MRU for {id}: {err}");
        }
    }

    fn resolve_restored_tab_meta(
        &self,
        workspace_id: &str,
        tab: &SessionTab,
    ) -> (Option<String>, Option<String>) {
        if let Some(home_url) = tab.pinned_home_url.as_deref()
            && let Some((ws_title, ws_note)) = self
                .workspaces
                .borrow()
                .get(workspace_id)
                .and_then(|ws| ws.pinned_meta(home_url))
        {
            return (
                ws_title.map(str::to_string).or_else(|| tab.custom_title.clone()),
                ws_note.map(str::to_string).or_else(|| tab.note.clone()),
            );
        }
        (tab.custom_title.clone(), tab.note.clone())
    }

    fn build_lazy_tab_list(&self, session: Session) -> TabList {
        let mut list = TabList::new();
        if !session.closed_urls.is_empty() {
            list.restore_closed_urls(session.closed_urls);
        }
        let mut active_tab_id = None;
        for (index, tab) in session.tabs.iter().enumerate() {
            let lazy_id = self.next_lazy_id();
            if let Some(home_url) = tab.pinned_home_url.as_deref() {
                list.push_lazy_pinned(lazy_id, &tab.url, &tab.title, home_url);
            } else {
                list.push_lazy(lazy_id, &tab.url, &tab.title);
            }
            let (meta_title, meta_note) = self.resolve_restored_tab_meta(&session.workspace_id, tab);
            if meta_title.is_some() || meta_note.is_some() {
                list.set_tab_meta(lazy_id, meta_title, meta_note);
            }
            if index == session.active {
                active_tab_id = Some(lazy_id);
            }
        }
        if let Some(active_id) = active_tab_id {
            list.select(active_id);
        }
        list
    }

    /// Loads lazy tab metadata (without creating live WebViews) for every inactive workspace
    /// so workspace tab counts are accurate immediately at startup.
    fn preload_inactive_workspaces(&self) {
        let inactive_ids: Vec<String> = {
            let workspaces = self.workspaces.borrow();
            let active_id = workspaces.active_id();
            workspaces
                .list()
                .iter()
                .filter(|ws| ws.id != active_id)
                .map(|ws| ws.id.clone())
                .collect()
        };
        for id in inactive_ids {
            let list = self.take_or_load_workspace_tabs(&id);
            self.inactive_tabs.borrow_mut().insert(id, list);
        }
    }

    fn take_or_load_workspace_tabs(&self, id: &str) -> TabList {
        if let Some(list) = self.inactive_tabs.borrow_mut().remove(id) {
            return list;
        }
        if !self.loaded_workspaces.borrow_mut().insert(id.to_string()) {
            return TabList::new();
        }
        let Some(profile) = &self.profile else {
            return TabList::new();
        };
        let restore_session = self.settings.borrow().restore_session;
        let session = if restore_session {
            Session::load_workspace(profile, id)
        } else {
            Session::default().with_workspace(id)
        };
        let pinned_urls = self
            .workspaces
            .borrow()
            .get(id)
            .map(Workspace::pinned_urls)
            .unwrap_or_default();
        let reconciled = reconcile_workspace_session(session, &pinned_urls);
        self.build_lazy_tab_list(reconciled)
    }

    fn select_workspace(&self, id: &str) {
        let old_active_id = {
            let workspaces = self.workspaces.borrow();
            if id == workspaces.active_id() || workspaces.get(id).is_none() {
                return;
            }
            workspaces.active_id().to_string()
        };

        self.save_session();

        let next_list = self.take_or_load_workspace_tabs(id);
        let old_list = std::mem::replace(&mut *self.tab_list.borrow_mut(), next_list);
        self.inactive_tabs
            .borrow_mut()
            .insert(old_active_id, old_list);
        self.workspaces.borrow_mut().select(id);
        self.touch_workspace_mru(id);

        self.activate_current_workspace_tab();
        self.sync_workspaces();
    }

    fn create_workspace(&self, name: &str) {
        let id = self.workspaces.borrow_mut().create(name).id.clone();
        self.save_workspace_file(&id);
        self.select_workspace(&id);
    }

    fn remove_workspace(&self, id: &str) {
        let was_active = self.workspaces.borrow().active_id() == id;
        let Some(next_active_id) = self.workspaces.borrow_mut().remove(id) else {
            return;
        };

        let removed_list = if was_active {
            let next_list = self.take_or_load_workspace_tabs(&next_active_id);
            std::mem::replace(&mut *self.tab_list.borrow_mut(), next_list)
        } else {
            self.inactive_tabs
                .borrow_mut()
                .remove(id)
                .unwrap_or_default()
        };
        self.loaded_workspaces.borrow_mut().remove(id);

        for entry in removed_list.entries() {
            self.discard_tab_controls(entry.id);
            if entry.loaded {
                self.with_engine(|engine| engine.close_tab(entry.id));
            }
        }

        if let Some(profile) = &self.profile {
            if let Err(err) = Workspaces::delete_workspace_file(profile, id) {
                eprintln!("nitium: cannot delete workspace {id}: {err}");
            }
            if let Err(err) = nitium_core::session::delete_workspace_state(profile, id) {
                eprintln!("nitium: cannot delete workspace session {id}: {err}");
            }
        }

        if was_active {
            self.touch_workspace_mru(&next_active_id);
            self.activate_current_workspace_tab();
        }
        self.sync_workspaces();
    }

    fn switch_workspace_relative(&self, delta: isize) {
        if let Some(id) = self.workspaces.borrow().relative_id(delta).map(str::to_string) {
            self.select_workspace(&id);
        }
    }

    fn rename_workspace(&self, id: &str, name: &str) {
        if self.workspaces.borrow_mut().rename(id, name) {
            self.save_workspace_file(id);
            self.sync_workspaces();
        }
    }

    fn workspace_search_changed(&self, query: &str) {
        *self.workspace_query.borrow_mut() = query.to_string();
        self.sync_workspaces();
    }

    fn workspace_search_accept(&self, query: &str) {
        let trimmed = query.trim();
        let first_match = {
            let workspaces = self.workspaces.borrow();
            let q = trimmed.to_lowercase();
            workspaces
                .list()
                .iter()
                .find(|ws| {
                    q.is_empty()
                        || ws.name.to_lowercase().contains(&q)
                        || ws.id.to_lowercase().contains(&q)
                })
                .map(|ws| ws.id.clone())
        };
        *self.workspace_query.borrow_mut() = String::new();
        if let Some(id) = first_match {
            self.select_workspace(&id);
        } else if !trimmed.is_empty() {
            self.create_workspace(trimmed);
        } else {
            self.sync_workspaces();
        }
    }

    fn toggle_sidebar(&self) {
        if let Some(browser) = self.browser() {
            browser.set_sidebar_open(!browser.get_sidebar_open());
        }
    }

    fn select_relative(&self, delta: isize) {
        let next = self.tab_list.borrow().relative_id(delta);
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    fn select_index(&self, index: usize) {
        let next = self.tab_list.borrow().id_at(index);
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    fn reopen_closed_tab(&self) {
        let url = self.tab_list.borrow_mut().pop_closed_url();
        if let Some(url) = url {
            self.open_tab(&url, true);
        }
    }

    // -- Navigation ---------------------------------------------------------

    /// Loads whatever the user typed (URL, domain or search terms) in the active tab.
    fn navigate(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let url = input::resolve(text, &self.settings.borrow().search_url);
        self.clear_suggestions();

        let active = self.tab_list.borrow().active().cloned();
        let Some(entry) = active else {
            self.open_tab(&url, true);
            return;
        };

        if let Some(page) = InternalPage::from_url(&url) {
            let new_id = if entry.loaded {
                self.discard_tab_controls(entry.id);
                self.with_engine(|engine| engine.close_tab(entry.id));
                Some(self.next_lazy_id())
            } else {
                None
            };
            let updated = {
                let mut list = self.tab_list.borrow_mut();
                list.convert_to_internal(entry.id, new_id, page)
                    .map(|(index, e)| (index, self.to_tab_info(e), e.id))
            };
            if let Some((index, row, target_id)) = updated {
                self.tabs.set_row_data(index, row);
                self.reset_internal_page_ephemeral_ui(page);
                self.show_tab(target_id, false);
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
                Some(self.next_lazy_id())
            } else {
                None
            };
            let updated = {
                let mut list = self.tab_list.borrow_mut();
                list.convert_to_note(entry.id, new_id, &note_url, &title)
                    .map(|(index, e)| (index, self.to_tab_info(e), e.id))
            };
            if let Some((index, row, target_id)) = updated {
                self.tabs.set_row_data(index, row);
                self.show_tab(target_id, false);
                self.save_session();
            }
            return;
        }

        if !entry.loaded {
            let live_id = self
                .engine
                .borrow()
                .as_ref()
                .map(|e| e.open_tab(&url, false));
            if let Some(live_id) = live_id {
                let updated = {
                    let mut list = self.tab_list.borrow_mut();
                    list.convert_to_web(entry.id, live_id, &url)
                        .map(|(index, e)| (index, self.to_tab_info(e)))
                };
                if let Some((index, row)) = updated {
                    self.tabs.set_row_data(index, row);
                    self.show_tab(live_id, false);
                }
            }
            return;
        }

        self.with_engine(|engine| engine.load_url(&url));
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }

    // -- Bookmarks and suggestions -------------------------------------------

    fn save_bookmarks(&self) {
        if let Some(profile) = &self.profile
            && let Err(err) = self.bookmarks.borrow().save(profile)
        {
            eprintln!("nitium: cannot save bookmarks: {err}");
        }
    }

    fn open_bookmark_popover(&self) {
        let active = self
            .tab_list
            .borrow()
            .active()
            .map(|entry| (entry.url.clone(), entry.title.clone()));
        let Some((url, page_title)) = active else {
            return;
        };
        if !input::is_web_url(&url) || InternalPage::from_url(&url).is_some() {
            return;
        }
        let bookmark = {
            let mut bm = self.bookmarks.borrow_mut();
            if bm.get(&url).is_none() {
                bm.add(&url, &page_title, unix_now());
            }
            bm.get(&url).cloned()
        };
        let Some(bm) = bookmark else {
            return;
        };
        self.save_bookmarks();
        if let Some(browser) = self.browser() {
            browser.set_bookmark_popover_url(bm.url.as_str().into());
            browser.set_bookmark_popover_title(bm.title.as_str().into());
            browser.set_bookmark_popover_note(bm.note.as_deref().unwrap_or("").into());
            browser.set_bookmark_popover_tags(bm.tags.join(", ").into());
            browser.set_bookmark_popover_open(true);
            if browser.get_active_page() == InternalPage::Bookmarks.id() {
                let filter = browser.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    fn save_bookmark_popover(&self, title: &str, note: &str, tags_csv: &str) {
        let Some(browser) = self.browser() else {
            return;
        };
        let url = browser.get_bookmark_popover_url().to_string();
        if url.is_empty() {
            browser.set_bookmark_popover_open(false);
            return;
        }
        let tags: Vec<String> = tags_csv
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let note_opt = {
            let trimmed = note.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        {
            let mut bm = self.bookmarks.borrow_mut();
            bm.rename(&url, title);
            bm.set_note(&url, note_opt);
            bm.set_tags(&url, tags);
        }
        self.save_bookmarks();
        browser.set_bookmark_popover_open(false);
        if browser.get_active_page() == InternalPage::Bookmarks.id() {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    fn remove_bookmark_popover(&self) {
        let Some(browser) = self.browser() else {
            return;
        };
        let url = browser.get_bookmark_popover_url().to_string();
        if !url.is_empty() {
            self.bookmarks.borrow_mut().remove(&url);
            self.save_bookmarks();
        }
        browser.set_bookmark_popover_open(false);
        if browser.get_active_page() == InternalPage::Bookmarks.id() {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    fn toggle_bookmark(&self) {
        let active = self
            .tab_list
            .borrow()
            .active()
            .map(|entry| (entry.url.clone(), entry.title.clone()));
        let Some((url, title)) = active else {
            return;
        };
        if InternalPage::from_url(&url).is_some() {
            return;
        }
        self.bookmarks
            .borrow_mut()
            .toggle(&url, &title, unix_now());
        if let Some(profile) = &self.profile {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(browser) = self.browser() {
            if browser.get_active_page() == InternalPage::Bookmarks.id() {
                let filter = browser.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
    }

    /// Bookmarks first, then history, without duplicates.
    fn suggestions_for(&self, text: &str) -> Vec<SuggestionInfo> {
        let mut out: Vec<SuggestionInfo> = Vec::new();
        let mut push = |title: &str, url: &str| {
            if out.len() >= MAX_SUGGESTIONS || out.iter().any(|s| s.url.as_str() == url) {
                return;
            }
            let title = if title.is_empty() { url } else { title };
            out.push(SuggestionInfo {
                title: title.into(),
                url: url.into(),
            });
        };
        for bookmark in self.bookmarks.borrow().search(text, MAX_SUGGESTIONS) {
            push(&bookmark.title, &bookmark.url);
        }
        for entry in self.history.borrow().suggest(text, MAX_SUGGESTIONS) {
            push(&entry.title, &entry.url);
        }
        out
    }

    fn address_edited(&self, text: &str) {
        self.set_suggestions(self.suggestions_for(text));
    }

    fn clear_suggestions(&self) {
        self.set_suggestions(Vec::new());
    }

    fn set_suggestions(&self, suggestions: Vec<SuggestionInfo>) {
        if let Some(browser) = self.browser() {
            browser.set_suggestions(ModelRc::new(VecModel::from(suggestions)));
            browser.set_suggestion_index(-1);
        }
    }

    // -- Shortcuts ----------------------------------------------------------

    /// Returns true when the key was consumed by the application.
    fn handle_shortcut(&self, event: &slint::language::KeyEvent) -> bool {
        // Escape in the address bar abandons the edit and returns to the page.
        if event.text == SharedString::from(Key::Escape) {
            let Some(browser) = self.browser() else {
                return false;
            };
            if browser.get_menu_visible() {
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
                let last = self.tab_list.borrow().last_id();
                if let Some(id) = last {
                    self.select_tab(id);
                }
            }
            Shortcut::Settings => self.open_internal_page(InternalPage::Settings),
            Shortcut::Bookmarks => self.open_internal_page(InternalPage::Bookmarks),
            Shortcut::History => self.open_internal_page(InternalPage::History),
            Shortcut::Notes => self.open_internal_page(InternalPage::Notes),
            Shortcut::NewNote => self.create_and_open_note(),
        }
        true
    }

    // -- Input method -----------------------------------------------------------

    /// A text field in the page gained (`Some`) or lost (`None`) focus.
    fn set_ime_field(&self, field: Option<DeviceRect>) {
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

    fn ime_preedit(&self, text: &str) {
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

    fn ime_commit(&self, text: &str) {
        let actions = self.ime.borrow_mut().commit(text);
        self.apply_ime(actions);
    }

    fn apply_ime(&self, actions: Vec<ImeAction>) {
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
    fn zoom_by(&self, next: impl FnOnce(f32) -> f32) {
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

    fn open_find(&self) {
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

    fn close_find(&self) {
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

    fn find_search(&self, query: &str) {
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
    fn find_step(&self, forward: bool) {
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

    fn run_find(&self, command: FindCommand<'_>) {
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

    fn show_find_status(&self, answer: Option<String>) {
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

    // -- Questions from the page ------------------------------------------------------

    fn active_tab_id(&self) -> Option<TabId> {
        self.tab_list.borrow().active_id()
    }

    fn queue_dialog(&self, owner: DialogOwner, dialog: PageDialog) {
        self.dialogs.borrow_mut().push((owner, dialog));
        let showing = self.browser().map_or(false, |b| b.get_dialog_visible());
        if !showing {
            self.refresh_dialog();
        }
    }

    /// Shows the oldest question asked by the browser or the active tab, or hides the
    /// dialog if there is none.
    fn refresh_dialog(&self) {
        let Some(browser) = self.browser() else {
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
        let weak_browser = self.browser.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(browser) = weak_browser.upgrade() {
                browser.invoke_show_dialog();
            }
        });
    }

    /// OK / Allow / Sign in (`accept`) or Cancel / Deny for the dialog on screen.
    fn answer_dialog(&self, accept: bool) {
        let Some(browser) = self.browser() else {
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
            browser.invoke_focus_content();
        }
    }

    /// The engine withdrew a control: forget it if it is still on screen.
    fn control_hidden(&self, id: ControlId) {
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

    fn open_file_picker(&self, tab: TabId, picker: PageFilePicker) {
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
    fn answer_file_picker(&self, id: ControlId, paths: Vec<PathBuf>) {
        let picker = {
            let mut pickers = self.file_pickers.borrow_mut();
            let position = pickers.iter().position(|(_, picker)| picker.control_id() == id);
            position.map(|position| pickers.remove(position).1)
        };
        if let Some(picker) = picker {
            picker.choose(paths);
        }
    }

    fn open_color_picker(&self, tab: TabId, picker: PageColorPicker) {
        let Some(browser) = self.browser() else {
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
        let weak_browser = self.browser.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(browser) = weak_browser.upgrade() {
                browser.invoke_show_color_picker();
            }
        });
    }

    /// OK (`Some`) or Cancel (`None`) in the color picker, or the request went away.
    fn answer_color_picker(&self, color: Option<slint::Color>) {
        let picker = self.color_picker.borrow_mut().take();
        if let Some(browser) = self.browser() {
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

    fn color_picker_color_changed(&self, color: slint::Color) {
        // A color typed into the hex field is not written back over the typing.
        if self.color_hex_typed.replace(false) {
            return;
        }
        if let Some(browser) = self.browser() {
            browser.set_color_picker_hex(rgb_of(color).to_hex().into());
        }
    }

    fn color_picker_hex_edited(&self, text: &str) {
        let (Some(rgb), Some(browser)) = (Rgb::from_hex(text), self.browser()) else {
            return;
        };
        let color = slint_color(rgb);
        if browser.get_color_picker_color() != color {
            self.color_hex_typed.set(true);
            browser.set_color_picker_color(color);
        }
    }

    /// Shows `text` at the pointer, or hides the tooltip.
    fn show_tooltip(&self, text: Option<String>) {
        let Some(browser) = self.browser() else {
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

    fn open_menu(&self, tab: TabId, menu: PageMenu) {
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

    fn open_select(&self, tab: TabId, select: PageSelect) {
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

    fn show_popup(&self, rows: Vec<MenuRow>, x: f32, y: f32, min_width: f32, popup: Popup) {
        self.dismiss_popup();
        let Some(browser) = self.browser() else {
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

    fn menu_activate(&self, index: usize) {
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
    fn menu_dismiss(&self) {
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
    fn dismiss_popup(&self) {
        let popup = self.popup.borrow_mut().take();
        if popup.is_some() {
            self.hide_popup();
        }
    }

    fn hide_popup(&self) {
        if let Some(browser) = self.browser() {
            browser.set_menu_visible(false);
        }
    }

    fn focus_page(&self) {
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }

    // -- Helpers ------------------------------------------------------------

    fn is_active(&self, tab: TabId) -> bool {
        self.tab_list.borrow().is_active(tab)
    }

    fn is_active_internal_page(&self) -> bool {
        self.tab_list
            .borrow()
            .active()
            .is_some_and(|e| input::is_internal_url(&e.url))
    }

    fn with_engine(&self, f: impl FnOnce(&dyn WebEngine)) {
        if let Some(engine) = self.engine.borrow().as_deref() {
            f(engine);
        }
    }

    fn with_web_engine(&self, f: impl FnOnce(&dyn WebEngine)) {
        if !self.is_active_internal_page() {
            self.with_engine(f);
        }
    }

    fn scale_factor(&self) -> f32 {
        self.host.scale_factor()
    }

    /// Edits a tab's entry in `tab_list` (or in `inactive_tabs` if it belongs to a background
    /// workspace), mirrors active-workspace changes to `tabs`, and refreshes the toolbar if it is
    /// the active tab.
    fn update_row(&self, tab: TabId, edit: impl FnOnce(&mut TabEntry)) {
        let in_active = self.tab_list.borrow().index_of(tab).is_some();
        if in_active {
            let updated = {
                let mut list = self.tab_list.borrow_mut();
                list.update(tab, edit)
                    .map(|(index, entry)| (index, self.to_tab_info(entry), entry.active))
            };
            if let Some((index, row, active)) = updated {
                let is_pinned = row.pinned;
                self.tabs.set_row_data(index, row);
                if is_pinned {
                    self.rebuild_sidebar_pinned_rows();
                }
                if active {
                    self.sync_active(false);
                }
            }
            return;
        }
        let mut inactive = self.inactive_tabs.borrow_mut();
        for list in inactive.values_mut() {
            if list.index_of(tab).is_some() {
                list.update(tab, edit);
                break;
            }
        }
    }

    /// Mirrors the active tab into the toolbar, address bar and window title.
    /// The address is left alone while the user is typing unless `force_address`.
    fn sync_active(&self, force_address: bool) {
        let active_entry = self.tab_list.borrow().active().cloned();
        let Some(entry) = active_entry else {
            return;
        };
        let Some(browser) = self.browser() else {
            return;
        };
        let is_internal = input::is_internal_url(&entry.url);
        browser.set_active_tab_pinned(entry.is_pinned());
        browser.set_can_go_back(!is_internal && entry.can_go_back);
        browser.set_can_go_forward(!is_internal && entry.can_go_forward);
        browser.set_loading(!is_internal && entry.loading);
        let page_zoom = if is_internal {
            zoom::DEFAULT
        } else {
            self.engine
                .borrow()
                .as_ref()
                .map_or(zoom::DEFAULT, |engine| engine.zoom())
        };
        browser.set_zoom_percent(zoom::percent(page_zoom));
        browser.set_bookmarked(!is_internal && self.bookmarks.borrow().contains(&entry.url));
        browser.set_window_title(if entry.title.is_empty() {
            "Nitium".into()
        } else {
            format!("{} — Nitium", entry.title).into()
        });
        if force_address || !browser.get_address_focused() {
            browser.set_address(input::display_url(&entry.url).into());
        }
    }

    // -- Settings (live auto-save) -------------------------------------------

    fn sync_settings_ui(&self) {
        let Some(browser) = self.browser() else {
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
        browser.set_settings_remote_debugging(settings.remote_debugging);
    }

    fn persist_settings(&self, status: &str) {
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
        if let Some(browser) = self.browser() {
            browser.set_settings_status(status.into());
        }
    }

    /// Re-resolves and applies the current theme (e.g. when an OS theme watcher fires).
    pub fn refresh_theme(&self) {
        self.apply_current_theme();
    }

    fn apply_current_theme(&self) {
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

    fn update_appearance(&self, edit: impl FnOnce(&mut Settings)) {
        edit(&mut self.settings.borrow_mut());
        self.persist_settings("Saved.");
        self.apply_current_theme();
    }

    fn set_home_url(&self, url: &str) {
        if let Err(err) = Settings::validate_home_url(url) {
            if let Some(browser) = self.browser() {
                browser.set_settings_status(err.to_string().into());
            }
            return;
        }
        self.settings.borrow_mut().home_url = url.trim().to_string();
        self.persist_settings("Saved.");
    }

    fn set_search_url(&self, url: &str) {
        if let Err(err) = Settings::validate_search_url(url) {
            if let Some(browser) = self.browser() {
                browser.set_settings_status(err.to_string().into());
            }
            return;
        }
        self.settings.borrow_mut().search_url = url.trim().to_string();
        self.persist_settings("Saved.");
    }

    fn select_search_preset(&self, index: usize) {
        if self.settings.borrow_mut().set_search_preset(index) {
            self.persist_settings("Saved.");
        } else if let Some(browser) = self.browser() {
            browser.set_settings_search_preset(SEARCH_PRESETS.len() as i32);
        }
    }

    fn set_restore_session(&self, restore: bool) {
        self.settings.borrow_mut().restore_session = restore;
        self.persist_settings("Saved.");
    }

    fn set_remote_debugging(&self, enabled: bool) {
        self.settings.borrow_mut().remote_debugging = enabled;
        self.persist_settings("Saved. Takes effect on next start.");
    }

    fn set_theme_scheme(&self, scheme: &str) {
        self.update_appearance(|s| {
            s.theme_scheme = scheme.to_string();
            if s.theme_scheme != "origiri" && s.theme_variant == "origiri-rice-card" {
                s.theme_variant = "dark".to_string();
            }
        });
    }

    fn set_theme_variant(&self, variant: &str) {
        self.update_appearance(|s| s.theme_variant = variant.to_string());
    }

    fn set_accent_color(&self, color: &str) {
        self.update_appearance(|s| s.accent_color = color.to_string());
    }

    fn set_corner_radius(&self, radius: &str) {
        self.update_appearance(|s| s.corner_radius = radius.to_string());
    }

    fn set_border_width(&self, width: &str) {
        self.update_appearance(|s| s.border_width = width.to_string());
    }

    fn set_ui_scale(&self, scale: &str) {
        self.update_appearance(|s| s.ui_scale = scale.to_string());
    }

    fn set_animation_speed(&self, speed: &str) {
        self.update_appearance(|s| s.animation_speed = speed.to_string());
    }

    fn set_tab_bar_layout(&self, layout: &str) {
        self.settings.borrow_mut().tab_bar_layout = layout.to_string();
        self.persist_settings("Saved.");
        if self.settings.borrow().tab_bar_layout == "vertical"
            && let Some(browser) = self.browser()
        {
            browser.set_sidebar_open(true);
        }
    }

    fn reset_appearance(&self) {
        self.update_appearance(Settings::reset_appearance);
    }

    fn clear_history(&self) {
        self.history.borrow_mut().clear();
        if let Some(browser) = self.browser() {
            browser.set_settings_status("Browsing history cleared.".into());
            if browser.get_active_page() == InternalPage::History.id() {
                let filter = browser.get_history_filter();
                self.populate_history(filter.as_str());
            }
        }
    }

    fn clear_bookmarks(&self) {
        self.bookmarks.borrow_mut().clear();
        if let Some(profile) = self.profile.as_ref() {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(browser) = self.browser() {
            browser.set_settings_status("Bookmarks cleared.".into());
            if browser.get_active_page() == InternalPage::Bookmarks.id() {
                let filter = browser.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
    }

    fn clear_browsing_data(&self) {
        self.with_engine(|engine| engine.clear_browsing_data());
        self.favicons.clear();
        self.favicon_images.borrow_mut().clear();
        self.rebuild_tabs_model();
        if let Some(browser) = self.browser() {
            browser.set_settings_status("Cookies and cache cleared.".into());
        }
    }

    // -- Bookmarks page ------------------------------------------------------

    fn filter_bookmarks(&self, query: &str) {
        self.populate_bookmarks(query);
    }

    fn populate_bookmarks(&self, query: &str) {
        let Some(browser) = self.browser() else {
            return;
        };
        let b = self.bookmarks.borrow();
        let entries = if query.trim().is_empty() {
            b.items_by_added()
        } else {
            b.search(query, 100)
        };
        let items: Vec<BookmarkItem> = entries
            .into_iter()
            .map(|entry| BookmarkItem {
                url: entry.url.as_str().into(),
                title: entry.title.as_str().into(),
            })
            .collect();
        browser.set_bookmarks_list(ModelRc::new(VecModel::from(items)));
    }

    fn open_bookmark(&self, url: &str) {
        self.navigate(url);
    }

    fn open_bookmark_new_tab(&self, url: &str) {
        self.open_tab(url, true);
    }

    fn remove_bookmark(&self, url: &str) {
        self.bookmarks.borrow_mut().remove(url);
        if let Some(profile) = &self.profile {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(browser) = self.browser() {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    // -- History page --------------------------------------------------------

    fn filter_history(&self, query: &str) {
        self.populate_history(query);
    }

    fn populate_history(&self, query: &str) {
        let Some(browser) = self.browser() else {
            return;
        };
        let h = self.history.borrow();
        let entries = if query.trim().is_empty() {
            h.recent(200)
        } else {
            h.suggest(query, 100)
        };
        let items: Vec<HistoryItem> = entries
            .into_iter()
            .map(|entry| HistoryItem {
                url: entry.url.into(),
                title: entry.title.into(),
                date_label: format_timestamp(entry.last_visit).into(),
                visits: entry.visits as i32,
            })
            .collect();
        browser.set_history_list(ModelRc::new(VecModel::from(items)));
    }

    fn open_history_item(&self, url: &str) {
        self.navigate(url);
    }

    fn open_history_new_tab(&self, url: &str) {
        self.open_tab(url, true);
    }

    fn remove_history_item(&self, url: &str) {
        self.history.borrow_mut().remove(url);
        if let Some(browser) = self.browser() {
            let filter = browser.get_history_filter();
            self.populate_history(filter.as_str());
        }
    }

    // -- Notes (`nitium://notes` & `nitium://note/<id>`) ---------------------

    fn populate_notes(&self, query: &str) {
        let Some(browser) = self.browser() else {
            return;
        };
        let store = self.notes.borrow();
        let items: Vec<NoteItem> = store
            .search(query)
            .into_iter()
            .map(|note| NoteItem {
                id: note.id.clone().into(),
                title: note.display_title().into(),
                preview: note.preview().into(),
                date_label: notes::format_display_date(note.updated_at).into(),
            })
            .collect();
        browser.set_notes_list(ModelRc::new(VecModel::from(items)));
    }

    fn sync_note_editor_ui(&self, note_id: &str) {
        let note = self
            .notes
            .borrow_mut()
            .get_or_create(note_id, self.profile.as_ref(), unix_now());
        let Some(browser) = self.browser() else {
            return;
        };
        browser.set_active_page("note".into());
        if let Some(note) = note {
            browser.set_active_note_id(note.id.into());
            browser.set_active_note_title(note.title.into());
            browser.set_active_note_body(note.body.into());
            browser.set_active_note_status("Saved".into());
        }
    }

    fn create_and_open_note(&self) {
        let note = self
            .notes
            .borrow_mut()
            .create(self.profile.as_ref(), unix_now());
        let url = input::note_url(&note.id);
        self.open_tab(&url, true);
    }

    fn open_note_by_id(&self, note_id: &str, in_new_tab: bool) {
        if !notes::is_valid_note_id(note_id) {
            return;
        }
        let url = input::note_url(note_id);
        if in_new_tab {
            self.open_tab(&url, true);
        } else if let Some(existing_id) = self.tab_list.borrow().find_by_url(&url) {
            self.select_tab(existing_id);
        } else {
            self.navigate(&url);
        }
    }

    fn edit_active_note(&self, title: Option<String>, body: Option<String>) {
        let Some(browser) = self.browser() else {
            return;
        };
        let note_id = browser.get_active_note_id().to_string();
        if note_id.is_empty() {
            return;
        }
        let updated_display_title = {
            let mut store = self.notes.borrow_mut();
            store
                .update(&note_id, title, body, unix_now())
                .map(|n| n.display_title().to_string())
        };
        let Some(display_title) = updated_display_title else {
            return;
        };

        // Keep open tabs displaying this note in sync with its updated title.
        let note_url = input::note_url(&note_id);
        {
            let mut list = self.tab_list.borrow_mut();
            let matching: Vec<TabId> = list
                .entries()
                .iter()
                .filter(|e| e.url.eq_ignore_ascii_case(&note_url))
                .map(|e| e.id)
                .collect();
            for tab_id in matching {
                if let Some((idx, entry)) = list.update(tab_id, |e| e.title = display_title.clone())
                {
                    self.tabs.set_row_data(idx, self.to_tab_info(entry));
                }
            }
            drop(list);
            self.rebuild_sidebar_pinned_rows();
        }
        self.sync_active(false);

        self.dirty_notes.borrow_mut().insert(note_id);
        browser.set_active_note_status("Saving…".into());
        let weak = self.weak_self.clone();
        self.note_autosave
            .start(slint::TimerMode::SingleShot, NOTE_AUTOSAVE_DEBOUNCE, move || {
                if let Some(this) = weak.upgrade() {
                    this.flush_dirty_notes();
                }
            });
    }

    fn flush_dirty_notes(&self) {
        let dirty: Vec<String> = self.dirty_notes.borrow_mut().drain().collect();
        if dirty.is_empty() {
            return;
        }
        if let Some(profile) = self.profile.as_ref() {
            let store = self.notes.borrow();
            for id in &dirty {
                if let Err(err) = store.save_note(profile, id) {
                    eprintln!("nitium: cannot save note {id}: {err}");
                }
            }
        }
        if let Some(browser) = self.browser() {
            if browser.get_active_page() == "note" {
                browser.set_active_note_status("Saved".into());
            } else if browser.get_active_page() == InternalPage::Notes.id() {
                let filter = browser.get_notes_filter();
                self.populate_notes(filter.as_str());
            }
        }
    }

    fn delete_active_note(&self) {
        let Some(browser) = self.browser() else {
            return;
        };
        let note_id = browser.get_active_note_id().to_string();
        if !note_id.is_empty() {
            self.delete_note_by_id(&note_id);
        }
    }

    fn delete_note_by_id(&self, note_id: &str) {
        self.dirty_notes.borrow_mut().remove(note_id);
        self.notes
            .borrow_mut()
            .delete(self.profile.as_ref(), note_id);
        let note_url = input::note_url(note_id);

        // Close any tabs showing the deleted note (falling back to Notes list if it was the active tab).
        let matching_tabs: Vec<TabId> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .filter(|e| e.url.eq_ignore_ascii_case(&note_url))
            .map(|e| e.id)
            .collect();
        for tab_id in matching_tabs {
            let is_only = self.tab_list.borrow().len() <= 1;
            if is_only {
                self.navigate(InternalPage::Notes.url());
            } else {
                self.close_tab(tab_id);
            }
        }
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::Notes.id()
        {
            let filter = browser.get_notes_filter();
            self.populate_notes(filter.as_str());
        }
    }

    fn clear_all_history(&self) {
        self.clear_history();
        if let Some(browser) = self.browser() {
            let filter = browser.get_history_filter();
            self.populate_history(filter.as_str());
        }
    }

    // -- Favicons ------------------------------------------------------------

    fn resolve_favicon(&self, url: &str) -> Option<Image> {
        let origin = favicons::origin_key(url)?;
        if let Some(cached) = self.favicon_images.borrow().get(&origin) {
            return cached.clone();
        }
        let image = self.favicons.get(&origin).map(|fav| {
            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                &fav.rgba, fav.width, fav.height,
            );
            Image::from_rgba8(buf)
        });
        self.favicon_images
            .borrow_mut()
            .insert(origin, image.clone());
        image
    }

    fn handle_favicon(&self, tab: TabId, width: u32, height: u32, rgba: Vec<u8>) {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba.len() != expected {
            return;
        }
        let current_url = self
            .tab_list
            .borrow()
            .get(tab)
            .map(|entry| entry.url.clone())
            .or_else(|| {
                self.inactive_tabs
                    .borrow()
                    .values()
                    .find_map(|list| list.get(tab).map(|entry| entry.url.clone()))
            });
        let Some(origin) = current_url.as_deref().and_then(favicons::origin_key) else {
            return;
        };

        self.favicons.put(&origin, width, height, &rgba);
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height);
        let image = Image::from_rgba8(buf);
        self.favicon_images
            .borrow_mut()
            .insert(origin.clone(), Some(image));

        // Refresh every visible tab in the active workspace sharing this origin.
        let updates: Vec<(usize, TabInfo)> = {
            let list = self.tab_list.borrow();
            list.entries()
                .iter()
                .enumerate()
                .filter(|(_, entry)| favicons::origin_key(&entry.url).as_deref() == Some(&origin))
                .map(|(index, entry)| (index, self.to_tab_info(entry)))
                .collect()
        };
        for (index, info) in updates {
            self.tabs.set_row_data(index, info);
        }
        self.rebuild_sidebar_pinned_rows();
    }

    fn to_tab_info(&self, entry: &TabEntry) -> TabInfo {
        let favicon = self.resolve_favicon(&entry.url);
        let has_favicon = favicon.is_some();
        let bm = self.bookmarks.borrow().get(&entry.url).cloned();
        let bm_title = bm
            .as_ref()
            .map(|b| b.title.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let bm_note = bm
            .and_then(|b| b.note)
            .unwrap_or_default();
        // Cascade display title: tab custom title > bookmark title > page title.
        let display_title = entry
            .custom_title
            .as_deref()
            .or(bm_title.as_deref())
            .unwrap_or(entry.title.as_str());
        let has_note = entry.note.is_some() || !bm_note.is_empty();
        TabInfo {
            id: entry.id as i32,
            title: display_title.into(),
            url: entry.url.as_str().into(),
            loading: entry.loading,
            active: entry.active,
            can_go_back: entry.can_go_back,
            can_go_forward: entry.can_go_forward,
            pinned: entry.is_pinned(),
            is_note: input::parse_note_id(&entry.url).is_some(),
            has_favicon,
            favicon: favicon.unwrap_or_default(),
            custom_title: entry.custom_title.as_deref().unwrap_or("").into(),
            note: entry.note.as_deref().unwrap_or("").into(),
            has_note,
            bookmark_note: bm_note.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use nitium_core::session::DEFAULT_WORKSPACE_ID;

    use super::*;

    fn scratch_profile(label: &str) -> Profile {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "nitium-shell-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Profile::from_dir(dir)
    }

    #[test]
    fn startup_pages_restores_session_tabs_and_closed_urls() {
        let profile = scratch_profile("restore");
        let saved = Session {
            tabs: vec![
                SessionTab::new("https://a.test/", "Alpha"),
                SessionTab::new("https://b.test/", "Beta"),
            ],
            active: 1,
            closed_urls: vec![
                "https://closed-1.test/".to_string(),
                "https://closed-2.test/".to_string(),
            ],
            ..Session::default()
        };
        saved.save(&profile).expect("save session");

        let settings = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let startup = startup_pages(&[], Some(&profile), &settings, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(startup.tabs, saved.tabs);
        assert_eq!(startup.active, 1);
        assert_eq!(startup.closed_urls, saved.closed_urls);

        let mut tab_list = TabList::new();
        tab_list.restore_closed_urls(startup.closed_urls);
        assert_eq!(
            tab_list.pop_closed_url().as_deref(),
            Some("https://closed-2.test/")
        );
        assert_eq!(
            tab_list.pop_closed_url().as_deref(),
            Some("https://closed-1.test/")
        );
        assert_eq!(tab_list.pop_closed_url(), None);

        let _ = fs::remove_dir_all(profile.dir());
    }

    #[test]
    fn startup_pages_preserves_closed_urls_when_session_tabs_empty() {
        let profile = scratch_profile("empty-tabs");
        let saved = Session::from_entries(&[], 0)
            .with_closed_urls(vec!["https://closed.test/".to_string()]);
        saved.save(&profile).expect("save session");

        let settings = Settings {
            restore_session: true,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let startup = startup_pages(&[], Some(&profile), &settings, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(startup.tabs, vec![SessionTab::new("https://home.test/", "")]);
        assert_eq!(startup.active, 0);
        assert_eq!(startup.closed_urls, vec!["https://closed.test/".to_string()]);

        let _ = fs::remove_dir_all(profile.dir());
    }

    #[test]
    fn startup_pages_skips_session_when_disabled_or_cli_args_present() {
        let profile = scratch_profile("disabled");
        let saved = Session::from_tabs(&["https://saved.test/".to_string()], 0)
            .with_closed_urls(vec!["https://closed.test/".to_string()]);
        saved.save(&profile).expect("save session");

        let disabled = Settings {
            restore_session: false,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let startup_disabled =
            startup_pages(&[], Some(&profile), &disabled, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(
            startup_disabled.tabs,
            vec![SessionTab::new("https://home.test/", "")]
        );
        assert!(startup_disabled.closed_urls.is_empty());

        let enabled = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let cli = vec!["https://cli.test/".to_string()];
        let startup_cli = startup_pages(&cli, Some(&profile), &enabled, DEFAULT_WORKSPACE_ID, &[]);
        assert_eq!(
            startup_cli.tabs,
            vec![SessionTab::new("https://cli.test/", "")]
        );
        assert!(startup_cli.closed_urls.is_empty());

        let _ = fs::remove_dir_all(profile.dir());
    }

    #[test]
    fn reconcile_workspace_session_preserves_runtime_urls_adds_new_and_drops_stale() {
        let session = Session {
            workspace_id: "work".to_string(),
            tabs: vec![
                SessionTab::pinned("https://mail.test/inbox/42", "Inbox (1)", "https://mail.test/"),
                SessionTab::pinned("https://stale.test/page", "Stale", "https://stale.test/"),
                SessionTab::new("https://docs.test/guide", "Guide"),
                SessionTab::new("https://notes.test/", "Notes"),
            ],
            active: 2,
            closed_urls: vec!["https://closed.test/".to_string()],
        };
        let pinned_urls = vec![
            "https://cal.test/".to_string(),
            "https://mail.test/".to_string(),
        ];

        let reconciled = reconcile_workspace_session(session, &pinned_urls);

        assert_eq!(reconciled.workspace_id, "work");
        assert_eq!(reconciled.closed_urls, vec!["https://closed.test/".to_string()]);
        assert_eq!(
            reconciled.tabs,
            vec![
                SessionTab::pinned("https://cal.test/", "", "https://cal.test/"),
                SessionTab::pinned("https://mail.test/inbox/42", "Inbox (1)", "https://mail.test/"),
                SessionTab::new("https://docs.test/guide", "Guide"),
                SessionTab::new("https://notes.test/", "Notes"),
            ]
        );
        assert_eq!(reconciled.active, 2);
    }

    #[test]
    fn reconcile_workspace_session_tracks_reordered_pinned_active_and_clamps_dropped() {
        let session = Session {
            workspace_id: "work".to_string(),
            tabs: vec![
                SessionTab::pinned("https://a.test/sub", "A", "https://a.test/"),
                SessionTab::pinned("https://b.test/sub", "B", "https://b.test/"),
                SessionTab::new("https://c.test/", "C"),
            ],
            active: 0,
            closed_urls: Vec::new(),
        };
        let reordered = reconcile_workspace_session(
            session.clone(),
            &["https://b.test/".to_string(), "https://a.test/".to_string()],
        );
        assert_eq!(reordered.active, 1);
        assert_eq!(reordered.tabs[1].url, "https://a.test/sub");

        // Active stale pinned tab is dropped -> active resets to 0.
        let dropped_active =
            reconcile_workspace_session(session, &["https://b.test/".to_string()]);
        assert_eq!(dropped_active.active, 0);
        assert_eq!(
            dropped_active.tabs,
            vec![
                SessionTab::pinned("https://b.test/sub", "B", "https://b.test/"),
                SessionTab::new("https://c.test/", "C"),
            ]
        );

        // Both empty -> active stays 0 without underflow.
        let empty = reconcile_workspace_session(Session::default(), &[]);
        assert!(empty.tabs.is_empty());
        assert_eq!(empty.active, 0);
    }

    #[test]
    fn startup_pages_opens_tmt_pinned_tabs_even_when_restore_session_disabled() {
        let profile = scratch_profile("tmt-pinned");
        let saved = Session {
            workspace_id: "work".to_string(),
            tabs: vec![SessionTab::new("https://ephemeral.test/", "Ephemeral")],
            active: 0,
            closed_urls: Vec::new(),
        };
        saved.save(&profile).expect("save session");

        let disabled = Settings {
            restore_session: false,
            home_url: "https://home.test/".to_string(),
            ..Settings::default()
        };
        let pinned = vec!["https://mail.test/".to_string()];
        let startup = startup_pages(&[], Some(&profile), &disabled, "work", &pinned);
        assert_eq!(
            startup.tabs,
            vec![SessionTab::pinned(
                "https://mail.test/",
                "",
                "https://mail.test/"
            )]
        );
        assert_eq!(startup.active, 0);

        let enabled = Settings {
            restore_session: true,
            ..Settings::default()
        };
        let startup_restored = startup_pages(&[], Some(&profile), &enabled, "work", &pinned);
        assert_eq!(
            startup_restored.tabs,
            vec![
                SessionTab::pinned("https://mail.test/", "", "https://mail.test/"),
                SessionTab::new("https://ephemeral.test/", "Ephemeral"),
            ]
        );
        assert_eq!(startup_restored.active, 1);

        let _ = fs::remove_dir_all(profile.dir());
    }
}
