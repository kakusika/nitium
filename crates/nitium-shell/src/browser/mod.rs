//! Browser application state: the tab list, the address bar and the glue between
//! the Slint UI, the [`WebEngine`] and the persistent stores of `nitium-core`.

mod bookmark_bar;
mod controls;
mod downloads;
mod engine;
mod favicons;
mod image_viewer;
mod live;
mod navigation;
mod pages;
mod passwords;
mod schedule;
mod settings;
mod shared;
mod tabs;
mod workspaces;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use nitium_passwords::PasswordVault;

use nitium_store::bookmarks::Bookmarks;
use nitium_store::bookmarks_tree::BookmarkTree;
use nitium_webview::controls::{FileRequest, PageColorPicker, PageDialog, PageFilePicker, TabId};
use nitium_store::downloads::DownloadsStore;
use nitium_store::favicons::FaviconCache;
use nitium_store::history::History;
use nitium_store::thumbnails::ThumbnailCache;
use nitium_webview::ime::ImeState;
use nitium_core::input::{self, InternalPage};
use nitium_core::menus::{MenuConfig, MenuContext};
use nitium_store::menus::load_menu_config;
use nitium_store::notes::NotesStore;
use nitium_store::profile::Profile;
use nitium_store::session::{SavedWindowView, SessionTab, load_open_windows, startup_pages};
use nitium_settings::Settings;
use nitium_store::settings::SettingsExt;
use nitium_core::tabs::{TabEntry, TabList};
use nitium_store::workspaces::Workspaces;
use nitium_core::zoom;
use slint::{Global, Image, Model, ModelRc, VecModel};

use nitium_webview::{DialogOwner, EngineFactory, WebEngine};

use crate::{
    BrowserLogic, ImageViewerLogic, LibraryLogic, MenuCommandOption, MenuEditorItem, MenuRow,
    PageControlsLogic, PasswordsLogic, ScheduleLogic, SettingsLogic, SidebarPinnedRow, TabInfo,
    Tokens, WebviewLogic, WorkspaceInfo,
};

use self::controls::Popup;
use self::downloads::DownloadManager;
use self::image_viewer::ImageViewerState;
use self::schedule::ScheduleCenter;
pub use self::schedule::{AlarmControl, AlarmsRingingFn, RingingAlarm};
use self::shared::SharedWorkspaceTabs;

pub(super) const MAX_SUGGESTIONS: usize = 8;
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const NOTE_AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(400);
/// How long to wait after an input-method preedit is cleared for a commit to follow.
pub(super) const IME_SETTLE_DELAY: Duration = Duration::from_millis(40);
/// Default inactivity duration before an unpinned background tab is discarded (15 minutes).
const DEFAULT_TAB_DISCARD_SECS: u64 = 15 * 60;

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

/// Wires Slint global callbacks to methods on an `Rc<BrowserApp>` without repetitive cloning blocks.
macro_rules! wire_callbacks {
    ($target:expr, $this:ident, {}) => {};
    ($target:expr, $this:ident, { $on_cb:ident(|| $body:expr) $(, $($rest:tt)*)? }) => {
        {
            let $this = $this.clone();
            $target.$on_cb(move || $body);
        }
        wire_callbacks!($target, $this, { $($($rest)*)? });
    };
    ($target:expr, $this:ident, { $on_cb:ident(|$($arg:ident),+| $body:expr) $(, $($rest:tt)*)? }) => {
        {
            let $this = $this.clone();
            $target.$on_cb(move |$($arg),+| $body);
        }
        wire_callbacks!($target, $this, { $($($rest)*)? });
    };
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
    /// Copies plain text to the host OS clipboard.
    pub copy_text: Rc<dyn Fn(&str)>,
    /// Copies an RGBA8 image (`width`, `height`, `rgba_bytes`) to the host OS clipboard.
    pub copy_image: Rc<dyn Fn(u32, u32, &[u8])>,
    /// Asks the user where to save a file with a suggested filename.
    pub save_file: Rc<dyn Fn(&str, Box<dyn FnOnce(Option<PathBuf>)>)>,
    /// Requests opening an additional browser window with optional initial URLs.
    pub open_new_window: Rc<dyn Fn(Vec<String>)>,
    /// Requests opening an additional browser window and pulling an existing tab into it.
    pub open_new_window_with_tab: Rc<dyn Fn(String, TabId)>,
    /// Invoked once on the primary window after the web engine finishes initializing.
    pub on_engine_ready: Rc<dyn Fn()>,
    /// Handed every alarm ringing now whenever that set changes (empty: all stopped). The
    /// host sounds the alarm and shows OS notifications; the primary window's host is used.
    pub alarms_ringing: Rc<AlarmsRingingFn>,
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
            copy_text: Rc::new(|_| {}),
            copy_image: Rc::new(|_, _, _| {}),
            save_file: Rc::new(|_, done| done(None)),
            open_new_window: Rc::new(|_| {}),
            open_new_window_with_tab: Rc::new(|_, _| {}),
            on_engine_ready: Rc::new(|| {}),
            alarms_ringing: Rc::new(|_, _| {}),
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

    /// Writes plain text to the host OS clipboard.
    pub fn on_copy_text(mut self, copy: impl Fn(&str) + 'static) -> Self {
        self.copy_text = Rc::new(copy);
        self
    }

    pub fn copy_text(&self, text: &str) {
        (self.copy_text)(text);
    }

    /// Writes an RGBA8 image to the host OS clipboard.
    pub fn on_copy_image(mut self, copy: impl Fn(u32, u32, &[u8]) + 'static) -> Self {
        self.copy_image = Rc::new(copy);
        self
    }

    pub fn copy_image(&self, width: u32, height: u32, rgba: &[u8]) {
        (self.copy_image)(width, height, rgba);
    }

    /// Asks the user for a save destination with `suggested_name`.
    pub fn on_save_file(
        mut self,
        save: impl Fn(&str, Box<dyn FnOnce(Option<PathBuf>)>) + 'static,
    ) -> Self {
        self.save_file = Rc::new(save);
        self
    }

    pub fn save_file(&self, suggested_name: &str, done: Box<dyn FnOnce(Option<PathBuf>)>) {
        (self.save_file)(suggested_name, done);
    }

    /// Registers the callback invoked when the user asks to open a new browser window (`Ctrl+N`).
    pub fn on_open_new_window(mut self, open: impl Fn(Vec<String>) + 'static) -> Self {
        self.open_new_window = Rc::new(open);
        self
    }

    pub fn open_new_window(&self, urls: Vec<String>) {
        (self.open_new_window)(urls);
    }

    pub fn on_open_new_window_with_tab(
        mut self,
        open: impl Fn(String, TabId) + 'static,
    ) -> Self {
        self.open_new_window_with_tab = Rc::new(open);
        self
    }

    pub fn open_new_window_with_tab(&self, workspace_id: String, tab: TabId) {
        (self.open_new_window_with_tab)(workspace_id, tab);
    }

    /// Registers a callback invoked once when the web engine finishes initializing.
    pub fn on_engine_ready(mut self, ready: impl Fn() + 'static) -> Self {
        self.on_engine_ready = Rc::new(ready);
        self
    }

    /// Sounds and notifies ringing alarms with `ringing` (see [`Self::alarms_ringing`]).
    pub fn on_alarms_ringing(
        mut self,
        ringing: impl Fn(&[RingingAlarm], &AlarmControl) + 'static,
    ) -> Self {
        self.alarms_ringing = Rc::new(ringing);
        self
    }

    /// Applies the theme `settings` pick to `tokens` and the host. Returns whether it is
    /// dark.
    pub(super) fn apply_theme(&self, tokens: &Tokens, settings: &Settings) -> bool {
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

/// How a newly created window initializes its first displayed tab once its engine is ready.
pub(crate) enum WindowInitMode {
    /// First window started from CLI arguments or persisted workspace session.
    PrimaryStartup {
        tabs: Vec<SessionTab>,
        active: usize,
    },
    /// Additional window opened via `Ctrl+N` or single-instance IPC URLs.
    NewTabs { urls: Vec<String> },
    /// Additional window restored from persisted `open_windows` (`SavedWindowView`).
    RestoredView { active_tab: usize },
    /// Additional window opened to pull an existing workspace tab into its own window.
    PullTab { tab_id: TabId },
}

pub struct BrowserApp {
    pub(super) weak_self: Weak<BrowserApp>,
    pub(super) window_id: u32,
    pub(super) next_window_id: Rc<Cell<u32>>,
    pub(super) parent_engine_owner: Option<Weak<BrowserApp>>,
    pub(super) peers: Rc<RefCell<Vec<Weak<BrowserApp>>>>,
    pub(super) host: BrowserHost,
    browser: slint::Weak<BrowserLogic<'static>>,
    controls: slint::Weak<PageControlsLogic<'static>>,
    settings_ui: slint::Weak<SettingsLogic<'static>>,
    library: slint::Weak<LibraryLogic<'static>>,
    schedule_ui: slint::Weak<ScheduleLogic<'static>>,
    passwords_ui: slint::Weak<PasswordsLogic<'static>>,
    image_viewer_ui: slint::Weak<ImageViewerLogic<'static>>,
    webview: slint::Weak<WebviewLogic<'static>>,
    tokens: slint::Weak<Tokens<'static>>,
    pub(super) engine_factory: EngineFactory,
    pub(super) engine_init_scheduled: Cell<bool>,
    pub(super) engine: RefCell<Option<Box<dyn WebEngine>>>,
    /// Authoritative workspace tab lists and live WebView ownership shared across all windows.
    pub(super) shared_tabs: Rc<RefCell<SharedWorkspaceTabs>>,
    /// The tab currently displayed in this window's viewport (future-ready for panes).
    pub(super) active_tab_id: Cell<Option<TabId>>,
    /// Built-in chrome page currently shown over this window without adding a workspace tab.
    pub(super) active_internal_page: Cell<Option<InternalPage>>,
    /// Slint view model mirrored from the active workspace's shared `TabList`.
    pub(super) tabs: Rc<VecModel<TabInfo>>,
    /// Flattened pinned-tree view model (Tomet section folders + pinned tabs) for the sidebar.
    pub(super) sidebar_pinned_rows: Rc<VecModel<SidebarPinnedRow>>,
    /// Ordered in-memory workspaces shared across all windows.
    pub(super) workspaces: Rc<RefCell<Workspaces>>,
    /// This window's currently selected workspace ID (independent per window).
    pub(super) active_workspace_id: RefCell<String>,
    /// Slint view model mirrored from `workspaces` (filtered by `workspace_query`).
    pub(super) workspaces_model: Rc<VecModel<WorkspaceInfo>>,
    /// Current filter text in the workspace switcher menu.
    pub(super) workspace_query: RefCell<String>,
    /// One-shot initialization payload consumed once the engine is ready.
    pub(super) init_mode: RefCell<Option<WindowInitMode>>,
    /// Last time each loaded tab was active (used to discard idle background tabs).
    pub(super) tab_last_active: RefCell<HashMap<TabId, Instant>>,
    /// Inactivity timeout after which unpinned background tabs are discarded (`None` = disabled).
    pub(super) tab_discard_timeout: Option<Duration>,
    pub(super) dark_mode: Cell<bool>,

    /// `None` when no profile directory could be determined; nothing is persisted then.
    pub(super) profile: Option<Profile>,
    pub(super) settings: Rc<RefCell<Settings>>,
    pub(super) menu_config: Rc<RefCell<MenuConfig>>,
    pub(super) menu_editor_context: RefCell<MenuContext>,
    pub(super) menu_editor_items: Rc<VecModel<MenuEditorItem>>,
    pub(super) menu_editor_available: Rc<VecModel<MenuCommandOption>>,
    pub(super) bookmarks: Rc<RefCell<Bookmarks>>,
    pub(super) bookmark_tree: Rc<RefCell<BookmarkTree>>,
    pub(super) collapsed_collections: RefCell<HashSet<String>>,
    pub(super) collapsed_bookmark_workspaces: RefCell<HashSet<String>>,
    pub(super) masonry_column_count: Cell<usize>,
    pub(super) thumbnails: ThumbnailCache,
    pub(super) thumbnail_images: RefCell<HashMap<String, Option<Image>>>,
    pub(super) thumbnail_fetching: Arc<Mutex<HashSet<String>>>,
    pub(super) history: Rc<RefCell<History>>,
    downloads: Rc<RefCell<DownloadManager>>,
    pub(super) favicons: Rc<FaviconCache>,
    pub(super) favicon_images: RefCell<HashMap<String, Option<Image>>>,
    pub(super) notes: Rc<RefCell<NotesStore>>,
    /// Alarms shared by every window (rings them and keeps each window's schedule UI in sync).
    pub(super) schedule: Rc<ScheduleCenter>,
    pub(super) dirty_notes: RefCell<HashSet<String>>,
    pub(super) note_autosave: slint::Timer,
    autosave: slint::Timer,
    pub(super) ime: RefCell<ImeState>,
    /// Questions waiting for the user, oldest first.
    pub(super) dialogs: RefCell<Vec<(DialogOwner, PageDialog)>>,
    popup: RefCell<Option<Popup>>,
    pub(super) menu_rows: Rc<VecModel<MenuRow>>,
    /// Where the pointer last was over the page, in physical pixels (a right click opens
    /// its context menu there).
    pub(super) last_pointer: Cell<(f32, f32)>,
    /// File requests waiting for the host's file dialog.
    pub(super) file_pickers: RefCell<Vec<(TabId, PageFilePicker)>>,
    /// The color request on screen.
    pub(super) color_picker: RefCell<Option<(TabId, PageColorPicker)>>,
    /// The last color change came from the hex field (so the field is not rewritten).
    pub(super) color_hex_typed: Cell<bool>,
    /// Built-in Bitwarden / Vaultwarden password manager state.
    pub(super) vault: Arc<Mutex<PasswordVault>>,
    /// Active tab URL mirrored for background password sync refreshes.
    pub(super) current_page_url: Arc<Mutex<String>>,
    /// Native Slint image viewer state (decoded image, EXIF, transforms, local siblings).
    image_viewer: Arc<Mutex<ImageViewerState>>,
}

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

impl BrowserApp {
    pub fn browser(&self) -> Option<BrowserLogic<'static>> {
        self.browser.upgrade()
    }

    pub fn controls(&self) -> Option<PageControlsLogic<'static>> {
        self.controls.upgrade()
    }

    pub fn settings_ui(&self) -> Option<SettingsLogic<'static>> {
        self.settings_ui.upgrade()
    }

    pub fn library(&self) -> Option<LibraryLogic<'static>> {
        self.library.upgrade()
    }

    pub fn schedule_ui(&self) -> Option<ScheduleLogic<'static>> {
        self.schedule_ui.upgrade()
    }

    pub fn passwords_ui(&self) -> Option<PasswordsLogic<'static>> {
        self.passwords_ui.upgrade()
    }

    pub fn image_viewer_ui(&self) -> Option<ImageViewerLogic<'static>> {
        self.image_viewer_ui.upgrade()
    }

    pub fn webview(&self) -> Option<WebviewLogic<'static>> {
        self.webview.upgrade()
    }

    pub fn tokens(&self) -> Option<Tokens<'static>> {
        self.tokens.upgrade()
    }

    /// Wires every UI callback to the browser. The engine itself is created later,
    /// from [`Self::on_rendering_notifier`], once the GPU device exists.
    #[allow(clippy::too_many_arguments)]
    pub fn install<'a>(
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        controls: PageControlsLogic<'a>,
        settings_ui: SettingsLogic<'a>,
        library: LibraryLogic<'a>,
        schedule_ui: ScheduleLogic<'a>,
        passwords_ui: PasswordsLogic<'a>,
        image_viewer_ui: ImageViewerLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        cli_args: Vec<String>,
        engine_factory: EngineFactory,
    ) -> Rc<Self> {
        let profile = Profile::default_location();
        let settings = profile.as_ref().map(Settings::load).unwrap_or_default();
        let menu_config = profile.as_ref().map(load_menu_config).unwrap_or_default();
        let bookmarks = profile.as_ref().map(Bookmarks::load).unwrap_or_default();
        let mut bookmark_tree = profile
            .as_ref()
            .map(BookmarkTree::load)
            .unwrap_or_default();
        if bookmark_tree.reconcile_with_pages(&bookmarks)
            && let Some(profile) = profile.as_ref()
        {
            let _ = bookmark_tree.save(profile);
        }
        let thumbnails = profile
            .as_ref()
            .map(ThumbnailCache::open)
            .unwrap_or_default();
        let history = profile.as_ref().map(History::open).unwrap_or_default();
        let downloads_store = profile
            .as_ref()
            .map(DownloadsStore::open)
            .unwrap_or_default();
        let downloads = Rc::new(RefCell::new(DownloadManager::new(downloads_store)));
        let favicons = Rc::new(profile.as_ref().map(FaviconCache::open).unwrap_or_default());
        let vault = Arc::new(Mutex::new(PasswordVault::open(
            profile.as_ref().map(Profile::passwords_dir),
        )));
        let notes = profile.as_ref().map(NotesStore::load).unwrap_or_default();
        let workspaces = profile.as_ref().map(Workspaces::load).unwrap_or_default();
        let saved_views = if cli_args.is_empty() && settings.restore_session {
            profile
                .as_ref()
                .map(load_open_windows)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let first_saved_view = saved_views
            .first()
            .filter(|view| workspaces.get(&view.workspace_id).is_some());
        let active_workspace_id = first_saved_view
            .map(|view| view.workspace_id.clone())
            .unwrap_or_else(|| workspaces.active_id().to_string());
        let pinned_urls = workspaces
            .get(&active_workspace_id)
            .map(nitium_store::workspaces::Workspace::pinned_urls)
            .unwrap_or_default();
        let mut startup = startup_pages(
            &cli_args,
            profile.as_ref(),
            &settings,
            &active_workspace_id,
            &pinned_urls,
        );
        if let Some(view) = first_saved_view
            && !startup.tabs.is_empty()
        {
            startup.active = view.active_tab.min(startup.tabs.len() - 1);
        }
        let mut shared_tabs = SharedWorkspaceTabs::new();
        {
            let list = shared_tabs.list_mut(&active_workspace_id);
            if !startup.closed_urls.is_empty() {
                list.restore_closed_urls(startup.closed_urls);
            }
            shared_tabs.loaded.insert(active_workspace_id.clone());
        }
        let dark_mode = host.apply_theme(&tokens, &settings);

        let peers: Rc<RefCell<Vec<Weak<BrowserApp>>>> = Rc::new(RefCell::new(Vec::new()));
        let next_window_id = Rc::new(Cell::new(1));
        let schedule = ScheduleCenter::new(
            profile.clone(),
            Rc::clone(&peers),
            Rc::clone(&host.alarms_ringing),
        );

        let this = Rc::new_cyclic(|weak| Self {
            weak_self: weak.clone(),
            window_id: 0,
            next_window_id: Rc::clone(&next_window_id),
            parent_engine_owner: None,
            peers: Rc::clone(&peers),
            host,
            browser: browser.as_weak(),
            controls: controls.as_weak(),
            settings_ui: settings_ui.as_weak(),
            library: library.as_weak(),
            schedule_ui: schedule_ui.as_weak(),
            passwords_ui: passwords_ui.as_weak(),
            image_viewer_ui: image_viewer_ui.as_weak(),
            webview: webview.as_weak(),
            tokens: tokens.as_weak(),
            engine_factory,
            engine_init_scheduled: Cell::new(false),
            engine: RefCell::new(None),
            shared_tabs: Rc::new(RefCell::new(shared_tabs)),
            active_tab_id: Cell::new(None),
            active_internal_page: Cell::new(None),
            tabs: Rc::new(VecModel::default()),
            sidebar_pinned_rows: Rc::new(VecModel::default()),
            workspaces: Rc::new(RefCell::new(workspaces)),
            active_workspace_id: RefCell::new(active_workspace_id),
            workspaces_model: Rc::new(VecModel::default()),
            workspace_query: RefCell::new(String::new()),
            init_mode: RefCell::new(Some(WindowInitMode::PrimaryStartup {
                tabs: startup.tabs,
                active: startup.active,
            })),
            tab_last_active: RefCell::new(HashMap::new()),
            tab_discard_timeout: resolve_tab_discard_timeout(),
            dark_mode: Cell::new(dark_mode),
            profile,
            settings: Rc::new(RefCell::new(settings)),
            menu_config: Rc::new(RefCell::new(menu_config)),
            menu_editor_context: RefCell::new(MenuContext::Page),
            menu_editor_items: Rc::new(VecModel::default()),
            menu_editor_available: Rc::new(VecModel::default()),
            bookmarks: Rc::new(RefCell::new(bookmarks)),
            bookmark_tree: Rc::new(RefCell::new(bookmark_tree)),
            collapsed_collections: RefCell::new(HashSet::new()),
            collapsed_bookmark_workspaces: RefCell::new(HashSet::new()),
            masonry_column_count: Cell::new(3),
            thumbnails,
            thumbnail_images: RefCell::new(HashMap::new()),
            thumbnail_fetching: Arc::new(Mutex::new(HashSet::new())),
            history: Rc::new(RefCell::new(history)),
            downloads,
            favicons,
            favicon_images: RefCell::new(HashMap::new()),
            notes: Rc::new(RefCell::new(notes)),
            schedule,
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
            vault,
            current_page_url: Arc::new(Mutex::new(String::new())),
            image_viewer: Arc::new(Mutex::new(ImageViewerState::default())),
        });
        peers.borrow_mut().push(Rc::downgrade(&this));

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
        controls.set_menu_rows(ModelRc::from(this.menu_rows.clone()));
        settings_ui.set_menu_editor_items(ModelRc::from(this.menu_editor_items.clone()));
        settings_ui.set_menu_editor_available(ModelRc::from(this.menu_editor_available.clone()));
        settings_ui.set_settings_system_scheme_available(crate::theme::system_scheme_available());
        this.preload_inactive_workspaces();
        this.sync_workspaces();
        this.sync_settings_ui();
        this.sync_menu_editor_ui();
        this.sync_bookmark_bar_local();
        this.sync_downloads_ui();
        this.init_passwords_ui();
        this.init_image_viewer_ui();

        Self::wire_browser_callbacks(&this, &browser);
        Self::wire_controls_callbacks(&this, &controls);
        Self::wire_settings_callbacks(&this, &settings_ui);
        Self::wire_library_callbacks(&this, &library);
        Self::wire_schedule_callbacks(&this, &schedule_ui);
        Self::wire_passwords_callbacks(&this, &passwords_ui);
        Self::wire_image_viewer_callbacks(&this, &image_viewer_ui);
        Self::wire_webview_callbacks(&this, &webview);
        this.schedule.start();

        this
    }

    /// Installs an additional browser window sharing persistent stores, workspace tab lists,
    /// settings, downloads, and the underlying web engine process with `peer`.
    #[allow(clippy::too_many_arguments)]
    pub fn install_additional<'a>(
        peer: &Rc<Self>,
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        controls: PageControlsLogic<'a>,
        settings_ui: SettingsLogic<'a>,
        library: LibraryLogic<'a>,
        schedule_ui: ScheduleLogic<'a>,
        passwords_ui: PasswordsLogic<'a>,
        image_viewer_ui: ImageViewerLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        urls: Vec<String>,
    ) -> Rc<Self> {
        let search_url = peer.settings.borrow().search_url.clone();
        let resolved: Vec<String> = if urls.is_empty() {
            vec![input::BLANK_URL.to_string()]
        } else {
            urls.into_iter()
                .map(|raw| input::resolve(&raw, &search_url))
                .collect()
        };
        let active_ws_id = peer.active_workspace_id();
        Self::install_peer_window(
            peer,
            host,
            browser,
            controls,
            settings_ui,
            library,
            schedule_ui,
            passwords_ui,
            image_viewer_ui,
            webview,
            tokens,
            active_ws_id,
            WindowInitMode::NewTabs { urls: resolved },
        )
    }

    /// Installs an additional browser window restored from a persisted [`SavedWindowView`].
    #[allow(clippy::too_many_arguments)]
    pub fn install_restored_view<'a>(
        peer: &Rc<Self>,
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        controls: PageControlsLogic<'a>,
        settings_ui: SettingsLogic<'a>,
        library: LibraryLogic<'a>,
        schedule_ui: ScheduleLogic<'a>,
        passwords_ui: PasswordsLogic<'a>,
        image_viewer_ui: ImageViewerLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        view: SavedWindowView,
    ) -> Rc<Self> {
        let active_ws_id = if peer.workspaces.borrow().get(&view.workspace_id).is_some() {
            view.workspace_id
        } else {
            peer.active_workspace_id()
        };
        Self::install_peer_window(
            peer,
            host,
            browser,
            controls,
            settings_ui,
            library,
            schedule_ui,
            passwords_ui,
            image_viewer_ui,
            webview,
            tokens,
            active_ws_id,
            WindowInitMode::RestoredView {
                active_tab: view.active_tab,
            },
        )
    }

    /// Installs an additional browser window that pulls an existing tab into its own window.
    #[allow(clippy::too_many_arguments)]
    pub fn install_pull_tab<'a>(
        peer: &Rc<Self>,
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        controls: PageControlsLogic<'a>,
        settings_ui: SettingsLogic<'a>,
        library: LibraryLogic<'a>,
        schedule_ui: ScheduleLogic<'a>,
        passwords_ui: PasswordsLogic<'a>,
        image_viewer_ui: ImageViewerLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        workspace_id: String,
        tab_id: TabId,
    ) -> Rc<Self> {
        let active_ws_id = if peer.workspaces.borrow().get(&workspace_id).is_some() {
            workspace_id
        } else {
            peer.active_workspace_id()
        };
        Self::install_peer_window(
            peer,
            host,
            browser,
            controls,
            settings_ui,
            library,
            schedule_ui,
            passwords_ui,
            image_viewer_ui,
            webview,
            tokens,
            active_ws_id,
            WindowInitMode::PullTab { tab_id },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn install_peer_window<'a>(
        peer: &Rc<Self>,
        host: BrowserHost,
        browser: BrowserLogic<'a>,
        controls: PageControlsLogic<'a>,
        settings_ui: SettingsLogic<'a>,
        library: LibraryLogic<'a>,
        schedule_ui: ScheduleLogic<'a>,
        passwords_ui: PasswordsLogic<'a>,
        image_viewer_ui: ImageViewerLogic<'a>,
        webview: WebviewLogic<'a>,
        tokens: Tokens<'a>,
        active_ws_id: String,
        init_mode: WindowInitMode,
    ) -> Rc<Self> {
        let window_id = peer.next_window_id.get();
        peer.next_window_id.set(window_id + 1);

        let dark_mode = host.apply_theme(&tokens, &peer.settings.borrow());
        let noop_factory: EngineFactory = Box::new(|_, _| {
            Err("additional window requires an active web engine host".into())
        });

        let this = Rc::new_cyclic(|weak| Self {
            weak_self: weak.clone(),
            window_id,
            next_window_id: Rc::clone(&peer.next_window_id),
            parent_engine_owner: Some(Rc::downgrade(peer)),
            peers: Rc::clone(&peer.peers),
            host,
            browser: browser.as_weak(),
            controls: controls.as_weak(),
            settings_ui: settings_ui.as_weak(),
            library: library.as_weak(),
            schedule_ui: schedule_ui.as_weak(),
            passwords_ui: passwords_ui.as_weak(),
            image_viewer_ui: image_viewer_ui.as_weak(),
            webview: webview.as_weak(),
            tokens: tokens.as_weak(),
            engine_factory: noop_factory,
            engine_init_scheduled: Cell::new(false),
            engine: RefCell::new(None),
            shared_tabs: Rc::clone(&peer.shared_tabs),
            active_tab_id: Cell::new(None),
            active_internal_page: Cell::new(None),
            tabs: Rc::new(VecModel::default()),
            sidebar_pinned_rows: Rc::new(VecModel::default()),
            workspaces: Rc::clone(&peer.workspaces),
            active_workspace_id: RefCell::new(active_ws_id),
            workspaces_model: Rc::new(VecModel::default()),
            workspace_query: RefCell::new(String::new()),
            init_mode: RefCell::new(Some(init_mode)),
            tab_last_active: RefCell::new(HashMap::new()),
            tab_discard_timeout: peer.tab_discard_timeout,
            dark_mode: Cell::new(dark_mode),
            profile: peer.profile.clone(),
            settings: Rc::clone(&peer.settings),
            menu_config: Rc::clone(&peer.menu_config),
            menu_editor_context: RefCell::new(MenuContext::Page),
            menu_editor_items: Rc::new(VecModel::default()),
            menu_editor_available: Rc::new(VecModel::default()),
            bookmarks: Rc::clone(&peer.bookmarks),
            bookmark_tree: Rc::clone(&peer.bookmark_tree),
            collapsed_collections: RefCell::new(HashSet::new()),
            collapsed_bookmark_workspaces: RefCell::new(HashSet::new()),
            masonry_column_count: Cell::new(3),
            thumbnails: peer.thumbnails.clone(),
            thumbnail_images: RefCell::new(HashMap::new()),
            thumbnail_fetching: Arc::clone(&peer.thumbnail_fetching),
            history: Rc::clone(&peer.history),
            downloads: Rc::clone(&peer.downloads),
            favicons: Rc::clone(&peer.favicons),
            favicon_images: RefCell::new(HashMap::new()),
            notes: Rc::clone(&peer.notes),
            schedule: Rc::clone(&peer.schedule),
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
            vault: Arc::clone(&peer.vault),
            current_page_url: Arc::new(Mutex::new(String::new())),
            image_viewer: Arc::new(Mutex::new(ImageViewerState::default())),
        });
        peer.peers.borrow_mut().push(Rc::downgrade(&this));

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
        controls.set_menu_rows(ModelRc::from(this.menu_rows.clone()));
        settings_ui.set_menu_editor_items(ModelRc::from(this.menu_editor_items.clone()));
        settings_ui.set_menu_editor_available(ModelRc::from(this.menu_editor_available.clone()));
        settings_ui.set_settings_system_scheme_available(crate::theme::system_scheme_available());
        this.rebuild_tabs_model();
        this.sync_workspaces();
        this.sync_settings_ui();
        this.sync_menu_editor_ui();
        this.sync_bookmark_bar_local();
        this.sync_downloads_ui_local();
        this.init_passwords_ui();
        this.init_image_viewer_ui();

        Self::wire_browser_callbacks(&this, &browser);
        Self::wire_controls_callbacks(&this, &controls);
        Self::wire_settings_callbacks(&this, &settings_ui);
        Self::wire_library_callbacks(&this, &library);
        Self::wire_schedule_callbacks(&this, &schedule_ui);
        Self::wire_passwords_callbacks(&this, &passwords_ui);
        Self::wire_image_viewer_callbacks(&this, &image_viewer_ui);
        Self::wire_webview_callbacks(&this, &webview);
        this.sync_schedule_ui();

        this
    }

    /// Returns this window's active workspace ID (falling back to the first workspace if removed).
    pub(super) fn active_workspace_id(&self) -> String {
        let id = self.active_workspace_id.borrow().clone();
        let workspaces = self.workspaces.borrow();
        if workspaces.get(&id).is_some() {
            id
        } else {
            workspaces.active_id().to_string()
        }
    }

    pub(super) fn relative_workspace_id(&self, delta: isize) -> Option<String> {
        let workspaces = self.workspaces.borrow();
        let list = workspaces.list();
        if list.len() <= 1 {
            return None;
        }
        let current_id = self.active_workspace_id.borrow();
        let current_idx = list
            .iter()
            .position(|w| w.id == *current_id)
            .unwrap_or(0) as isize;
        let next = (current_idx + delta).rem_euclid(list.len() as isize) as usize;
        list.get(next).map(|w| w.id.clone())
    }

    /// Whether session restoration is enabled in user settings.
    pub fn restore_session_enabled(&self) -> bool {
        self.settings.borrow().restore_session
    }

    fn snapshot_window_view(&self) -> SavedWindowView {
        let ws_id = self.active_workspace_id();
        let active_tab = self
            .active_tab_id()
            .and_then(|id| {
                self.shared_tabs
                    .borrow()
                    .list(&ws_id)
                    .and_then(|list| list.index_of(id))
            })
            .unwrap_or(0);
        SavedWindowView {
            workspace_id: ws_id,
            active_tab,
        }
    }

    /// Persists the list of all currently open window views to `session.db` (`open_windows`).
    pub fn save_open_windows(&self) {
        let Some(profile) = &self.profile else {
            return;
        };
        let all_windows: Vec<Rc<BrowserApp>> = {
            let mut list = self.peers.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        let views: Vec<SavedWindowView> = all_windows
            .into_iter()
            .map(|win| win.snapshot_window_view())
            .collect();
        if let Err(err) = nitium_store::session::save_open_windows(profile, &views) {
            eprintln!("nitium: cannot save open windows: {err}");
        }
    }

    /// Invokes `f` on every other live [`BrowserApp`] window in this process.
    pub(super) fn for_each_peer(&self, mut f: impl FnMut(&BrowserApp)) {
        let peers: Vec<Rc<BrowserApp>> = {
            let mut list = self.peers.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        for peer in peers {
            if peer.window_id != self.window_id {
                f(&peer);
            }
        }
    }

    /// Finds another live [`BrowserApp`] window by its `window_id`.
    pub(super) fn find_peer(&self, window_id: u32) -> Option<Rc<BrowserApp>> {
        let mut list = self.peers.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        list.iter()
            .filter_map(Weak::upgrade)
            .find(|p| p.window_id == window_id)
    }

    /// Returns how many live browser windows currently exist in this process.
    pub(super) fn live_window_count(&self) -> usize {
        let mut list = self.peers.borrow_mut();
        list.retain(|w| w.strong_count() > 0);
        list.len()
    }

    /// Re-syncs tab models on every peer window currently viewing `ws_id`, and updates
    /// workspace tab-count badges on all peers.
    pub(super) fn sync_peers_for_workspace(&self, ws_id: &str) {
        self.for_each_peer(|peer| {
            if peer.active_workspace_id() == ws_id {
                peer.rebuild_tabs_model();
                peer.sync_active(false);
            }
            peer.sync_workspaces_local();
        });
    }

    /// Releases this window's live WebViews back to lazy workspace tabs and detaches its engine
    /// handle when closing.
    ///
    /// Under the synced-view model:
    /// - Closing a non-last window keeps tabs in the workspace (converting this window's live
    ///   WebViews back to lazy tabs, and cleaning up an untouched blank Start tab if it was the
    ///   only thing shown here).
    /// - Closing the last window saves all workspaces and preserves the last `open_windows`
    ///   snapshot for the next startup.
    pub fn close_window_cleanup(&self) {
        self.flush_dirty_notes();
        let remaining_peers: Vec<Rc<BrowserApp>> = {
            let mut list = self.peers.borrow_mut();
            list.retain(|w| w.strong_count() > 0);
            list.iter()
                .filter_map(Weak::upgrade)
                .filter(|p| p.window_id != self.window_id)
                .collect()
        };

        if remaining_peers.is_empty() {
            // Last window: save all workspaces and the current open_windows snapshot before exit.
            self.save_all();
            self.with_engine(|engine| engine.close_window());
            self.engine.borrow_mut().take();
            self.peers.borrow_mut().clear();
            return;
        }

        // Non-last window: clean up an untouched blank Start tab if this window was showing one
        // and the workspace has other tabs.
        let mut affected_workspaces: HashSet<String> = HashSet::new();
        if let Some(active_id) = self.active_tab_id() {
            let ws_id = self.active_workspace_id();
            let should_drop_blank = {
                let shared = self.shared_tabs.borrow();
                shared.list(&ws_id).is_some_and(|list| {
                    list.len() > 1
                        && list.get(active_id).is_some_and(|e| {
                            !e.is_pinned()
                                && input::display_url(&e.url).is_empty()
                                && !e.can_go_back
                                && !e.can_go_forward
                        })
                })
            };
            let used_by_peer = remaining_peers
                .iter()
                .any(|p| p.active_tab_id() == Some(active_id));
            if should_drop_blank && !used_by_peer {
                let mut shared = self.shared_tabs.borrow_mut();
                shared.list_mut(&ws_id).close(active_id);
                shared.clear_live_owner(active_id);
                drop(shared);
                self.discard_tab_controls(active_id);
                affected_workspaces.insert(ws_id);
            }
        }

        // Handle every remaining live WebView owned by this window:
        // - Actively playing media tabs (`audible`) are adopted by a surviving window so
        //   music/video keeps playing seamlessly (controllable via Media Controller / Live Pages).
        // - All other tabs are unloaded back to lazy placeholders to free renderer memory.
        let can_transfer = self
            .engine
            .borrow()
            .as_ref()
            .is_some_and(|e| e.supports_tab_transfer());
        let survivor = remaining_peers.first();
        let owned_tabs = self.shared_tabs.borrow().tabs_owned_by(self.window_id);
        for (ws_id, old_id) in owned_tabs {
            let is_audible = self
                .shared_tabs
                .borrow()
                .list(&ws_id)
                .and_then(|list| list.get(old_id))
                .is_some_and(|e| e.audible);

            if is_audible
                && can_transfer
                && let Some(target) = survivor
            {
                target.with_engine(|engine| engine.adopt_tab(old_id));
                self.shared_tabs
                    .borrow_mut()
                    .set_live_owner(old_id, target.window_id);
                self.discard_tab_controls(old_id);
                affected_workspaces.insert(ws_id);
                continue;
            }

            let lazy_id = self.next_lazy_id();
            {
                let mut shared = self.shared_tabs.borrow_mut();
                shared.clear_live_owner(old_id);
                let list = shared.list_mut(&ws_id);
                list.unload_to_lazy(old_id, lazy_id);
            }
            self.discard_tab_controls(old_id);
            affected_workspaces.insert(ws_id);
        }

        self.active_tab_id.set(None);
        self.with_engine(|engine| engine.close_window());
        self.engine.borrow_mut().take();
        self.peers
            .borrow_mut()
            .retain(|w| w.upgrade().is_some_and(|p| p.window_id != self.window_id));

        for ws_id in &affected_workspaces {
            for peer in &remaining_peers {
                if peer.active_workspace_id() == *ws_id {
                    peer.rebuild_tabs_model();
                    peer.sync_active(false);
                }
                peer.sync_workspaces_local();
            }
        }
        for peer in &remaining_peers {
            peer.refresh_live_pages_if_open();
        }

        // Persist updated workspaces and the remaining open windows so the closed window stays closed.
        if let Some(survivor) = remaining_peers.first() {
            survivor.save_all();
        }
    }

    fn wire_browser_callbacks(this: &Rc<Self>, browser: &BrowserLogic<'_>) {
        wire_callbacks!(browser, this, {
            // Tabs & folders
            on_new_tab(|| this.new_tab()),
            on_close_tab(|id| this.close_tab(id as TabId)),
            on_select_tab(|id| this.select_tab(id as TabId)),
            on_toggle_pin_tab(|id| this.toggle_pin_tab(id as TabId)),
            on_toggle_pin_active_tab(|| this.toggle_pin_active_tab()),
            on_update_tab_meta(|id, custom_title, note| {
                this.update_tab_meta(id as TabId, custom_title.as_str(), note.as_str())
            }),
            on_reload_tab(|id| this.reload_tab(id as TabId)),
            on_duplicate_tab(|id| this.duplicate_tab(id as TabId)),
            on_close_other_tabs(|id| this.close_other_tabs(id as TabId)),
            on_reorder_tab(|from, to| this.reorder_tab(from as TabId, to as TabId)),
            on_move_tab_to_folder(|id, folder| {
                this.move_tab_to_folder(id as TabId, folder.as_str())
            }),
            on_toggle_folder(|path| this.toggle_folder(path.as_str())),
            on_create_folder(|name| this.create_folder(name.as_str())),
            on_create_subfolder(|parent, name| {
                this.create_subfolder(parent.as_str(), name.as_str())
            }),
            on_move_folder(|src, dest| this.move_folder(src.as_str(), dest.as_str())),
            on_rename_folder(|path, name| this.rename_folder(path.as_str(), name.as_str())),
            on_delete_folder(|path| this.delete_folder(path.as_str())),

            // Workspaces & chrome
            on_select_workspace(|id| this.select_workspace(id.as_str())),
            on_create_workspace(|name| this.create_workspace(name.as_str())),
            on_rename_workspace(|id, name| this.rename_workspace(id.as_str(), name.as_str())),
            on_remove_workspace(|id| this.remove_workspace(id.as_str())),
            on_workspace_search_changed(|query| this.workspace_search_changed(query.as_str())),
            on_workspace_search_accept(|query| this.workspace_search_accept(query.as_str())),
            on_toggle_sidebar(|| this.toggle_sidebar()),
            on_toggle_bookmark_bar(|| this.toggle_bookmark_bar()),
            on_open_bookmark_bar_item(|url, new_tab| {
                this.open_bookmark_bar_item(url.as_str(), new_tab)
            }),
            on_open_bookmark_bar_folder(|path, x, y| {
                this.open_bookmark_bar_folder(path.as_str(), x, y)
            }),
            on_open_bookmark_bar_source_menu(|x, y| this.open_bookmark_bar_source_menu(x, y)),

            // Navigation, shortcuts, zoom & find
            on_navigate(|text| this.navigate(text.as_str())),
            on_address_edited(|text| this.address_edited(text.as_str())),
            on_toggle_bookmark(|| this.toggle_bookmark()),
            on_back(|| this.with_web_engine(|engine| engine.go_back())),
            on_forward(|| this.with_web_engine(|engine| engine.go_forward())),
            on_reload(|| this.with_web_engine(|engine| engine.reload())),
            on_shortcut(|event| this.handle_shortcut(&event)),
            on_find_changed(|text| this.find_search(text.as_str())),
            on_find_next(|| this.find_step(true)),
            on_find_previous(|| this.find_step(false)),
            on_find_close(|| this.close_find()),
            on_reset_zoom(|| this.zoom_by(|_| zoom::DEFAULT)),

            // Built-in page openers
            on_open_settings(|| this.open_internal_page(InternalPage::Settings)),
            on_open_bookmarks(|| this.open_internal_page(InternalPage::Bookmarks)),
            on_open_history(|| this.open_internal_page(InternalPage::History)),
            on_open_downloads(|| this.open_internal_page(InternalPage::Downloads)),
            on_open_notes(|| this.open_internal_page(InternalPage::Notes)),
            on_open_live_pages(|| this.open_internal_page(InternalPage::Live)),
            on_open_schedule(|| this.open_internal_page(InternalPage::Schedule)),
            on_toggle_mute_tab(|id| this.toggle_mute_tab(id as TabId)),
            on_create_note(|| this.create_and_open_note()),
            on_new_window(|| this.host.open_new_window(Vec::new())),
            on_open_app_menu(|x, y| this.open_app_menu(x, y)),
        });
    }

    fn wire_controls_callbacks(this: &Rc<Self>, controls: &PageControlsLogic<'_>) {
        wire_callbacks!(controls, this, {
            on_dialog_accept(|| this.answer_dialog(true)),
            on_dialog_cancel(|| this.answer_dialog(false)),
            on_menu_activate(|index| this.menu_activate(index.max(0) as usize)),
            on_menu_dismiss(|| this.menu_dismiss()),
            on_open_tab_context_menu(|tab_id, x, y| {
                this.open_tab_context_menu(tab_id as TabId, x, y)
            }),
            on_color_picker_accept(|color| this.answer_color_picker(Some(color))),
            on_color_picker_cancel(|| this.answer_color_picker(None)),
            on_color_picker_color_changed(|color| this.color_picker_color_changed(color)),
            on_color_picker_hex_edited(|text| this.color_picker_hex_edited(&text)),
        });
    }

    fn wire_settings_callbacks(this: &Rc<Self>, settings_ui: &SettingsLogic<'_>) {
        wire_callbacks!(settings_ui, this, {
            on_set_home_url(|url| this.set_home_url(url.as_str())),
            on_set_search_url(|url| this.set_search_url(url.as_str())),
            on_select_search_preset(|index| {
                if index >= 0 {
                    this.select_search_preset(index as usize);
                }
            }),
            on_set_restore_session(|restore| this.set_restore_session(restore)),
            on_set_remote_debugging(|enabled| this.set_remote_debugging(enabled)),
            on_set_theme_scheme(|scheme| this.set_theme_scheme(scheme.as_str())),
            on_set_theme_variant(|variant| this.set_theme_variant(variant.as_str())),
            on_set_accent_color(|color| this.set_accent_color(color.as_str())),
            on_set_corner_radius(|radius| this.set_corner_radius(radius.as_str())),
            on_set_border_width(|width| this.set_border_width(width.as_str())),
            on_set_ui_scale(|scale| this.set_ui_scale(scale.as_str())),
            on_set_animation_speed(|speed| this.set_animation_speed(speed.as_str())),
            on_set_tab_bar_layout(|layout| this.set_tab_bar_layout(layout.as_str())),
            on_set_bookmark_bar_visible(|visible| this.set_bookmark_bar_visible(visible)),
            on_set_bookmark_bar_source(|source| this.set_bookmark_bar_source(source.as_str())),
            on_set_download_dir(|dir| this.set_download_dir(dir.as_str())),
            on_browse_download_dir(|| this.browse_download_dir()),
            on_reset_appearance(|| this.reset_appearance()),
            on_clear_history(|| this.clear_history()),
            on_clear_bookmarks(|| this.clear_bookmarks()),
            on_clear_browsing_data(|| this.clear_browsing_data()),
            on_select_menu_editor_context(|ctx| this.select_menu_editor_context(ctx.as_str())),
            on_menu_editor_move(|index, delta| {
                if index >= 0 {
                    this.menu_editor_move(index as usize, delta as isize);
                }
            }),
            on_menu_editor_remove(|index| {
                if index >= 0 {
                    this.menu_editor_remove(index as usize);
                }
            }),
            on_menu_editor_add_command(|id| this.menu_editor_add_command(id.as_str())),
            on_menu_editor_add_separator(|| this.menu_editor_add_separator()),
            on_menu_editor_reset_context(|| this.menu_editor_reset_context()),
        });
    }

    fn wire_schedule_callbacks(this: &Rc<Self>, schedule_ui: &ScheduleLogic<'_>) {
        wire_callbacks!(schedule_ui, this, {
            on_new_event(|date| this.new_event(date.as_str())),
            on_edit_event(|key| this.edit_event(key.as_str())),
            on_toggle_alarm(|key, on| this.schedule.set_alarm(key.as_str(), on)),
            on_delete_event(|key| this.schedule.delete_occurrence(key.as_str())),
            on_edit_recurring(|id| this.edit_recurring(id.as_str())),
            on_toggle_recurring_alarm(|id, on| this.schedule.set_recurring_alarm(id.as_str(), on)),
            on_delete_recurring(|id| this.schedule.delete_recurring(id.as_str())),
            on_toggle_editor_day(|index| this.toggle_editor_day(index)),
            on_set_editor_days(|preset| this.set_editor_days_preset(preset.as_str())),
            on_save_event(|| this.save_event()),
            on_cancel_event_edit(|| this.cancel_event_edit()),
            on_stop_alarm(|key| this.schedule.stop(key.as_str())),
            on_snooze_alarm(|key| this.schedule.snooze(key.as_str())),
        });
    }

    fn wire_library_callbacks(this: &Rc<Self>, library: &LibraryLogic<'_>) {
        wire_callbacks!(library, this, {
            on_open_bookmark_popover(|| this.open_bookmark_popover()),
            on_save_bookmark_popover(|title, note, tags| {
                this.save_bookmark_popover(title.as_str(), note.as_str(), tags.as_str())
            }),
            on_remove_bookmark_popover(|| this.remove_bookmark_popover()),
            on_filter_bookmarks(|query| this.filter_bookmarks(query.as_str())),
            on_select_bookmark_collection(|path| this.select_bookmark_collection(path.as_str())),
            on_select_bookmark_tag(|tag| this.select_bookmark_tag(tag.as_str())),
            on_set_bookmarks_view_mode(|mode| this.set_bookmarks_view_mode(mode.as_str())),
            on_set_bookmarks_card_size(|size| this.set_bookmarks_card_size(size.as_str())),
            on_set_bookmarks_show_thumbnails(|show| this.set_bookmarks_show_thumbnails(show)),
            on_set_bookmarks_masonry_columns(|cols| this.set_bookmarks_masonry_columns(cols)),
            on_set_bookmarks_sort(|sort| this.set_bookmarks_sort(sort.as_str())),
            on_toggle_bookmark_collection(|path| this.toggle_bookmark_collection(path.as_str())),
            on_toggle_bookmark_workspace(|key| this.toggle_bookmark_workspace(key.as_str())),
            on_create_bookmark_collection(|parent, name| {
                this.create_bookmark_collection(parent.as_str(), name.as_str())
            }),
            on_rename_bookmark_collection(|path, name| {
                this.rename_bookmark_collection(path.as_str(), name.as_str())
            }),
            on_delete_bookmark_collection(|path| this.delete_bookmark_collection(path.as_str())),
            on_move_bookmark_collection(|src, dest| {
                this.move_bookmark_collection(src.as_str(), dest.as_str())
            }),
            on_move_bookmark_to_collection(|url, dest| {
                this.move_bookmark_to_collection(url.as_str(), dest.as_str())
            }),
            on_add_bookmark_to_workspace(|url, ws_id, folder| {
                this.add_bookmark_to_workspace(url.as_str(), ws_id.as_str(), folder.as_str())
            }),
            on_edit_bookmark(|url| this.open_bookmark_popover_for_url(url.as_str())),
            on_open_bookmark(|url| this.open_bookmark(url.as_str())),
            on_open_bookmark_new_tab(|url| this.open_bookmark_new_tab(url.as_str())),
            on_remove_bookmark(|url| this.remove_bookmark(url.as_str())),
            on_filter_history(|query| this.filter_history(query.as_str())),
            on_open_history_item(|url| this.open_history_item(url.as_str())),
            on_open_history_new_tab(|url| this.open_history_new_tab(url.as_str())),
            on_remove_history_item(|url| this.remove_history_item(url.as_str())),
            on_clear_all_history(|| this.clear_all_history()),
            on_toggle_downloads_popover(|| this.toggle_downloads_popover()),
            on_filter_downloads(|query| this.populate_downloads(query.as_str())),
            on_pause_download(|id| this.pause_download(id)),
            on_resume_download(|id| this.resume_download(id)),
            on_cancel_download(|id| this.cancel_download(id)),
            on_open_download_file(|path| this.open_download_file(path.as_str())),
            on_reveal_download_folder(|path| this.reveal_download_folder(path.as_str())),
            on_remove_download(|id| this.remove_download(id)),
            on_clear_downloads(|| this.clear_downloads()),
            on_filter_notes(|query| this.populate_notes(query.as_str())),
            on_open_note(|id| this.open_note_by_id(id.as_str(), false)),
            on_open_note_new_tab(|id| this.open_note_by_id(id.as_str(), true)),
            on_delete_note(|id| this.delete_note_by_id(id.as_str())),
            on_edit_note_title(|title| this.edit_active_note(Some(title.to_string()), None)),
            on_edit_note_body(|body| this.edit_active_note(None, Some(body.to_string()))),
            on_delete_active_note(|| this.delete_active_note()),
            on_filter_start_suggestions(|q| this.filter_start_suggestions(q.as_str())),
            on_toggle_media_popover(|| this.toggle_media_popover()),
            on_filter_live_pages(|query| this.filter_live_pages(query.as_str())),
            on_refresh_live_pages(|| this.refresh_live_pages()),
            on_jump_to_live_page(|ws_id, tab_id| {
                this.jump_to_live_page(ws_id.as_str(), tab_id as TabId)
            }),
            on_sleep_live_page(|ws_id, tab_id| {
                this.sleep_live_page(ws_id.as_str(), tab_id as TabId);
            }),
            on_sleep_all_inactive_pages(|| this.sleep_all_inactive_pages()),
            on_close_live_page(|ws_id, tab_id| {
                this.close_live_page(ws_id.as_str(), tab_id as TabId)
            }),
            on_toggle_mute_live_page(|tab_id| this.toggle_mute_tab(tab_id as TabId)),
            on_toggle_media_live_page(|tab_id| this.toggle_media_live_page(tab_id as TabId)),
        });
    }

    fn wire_passwords_callbacks(this: &Rc<Self>, passwords: &PasswordsLogic<'_>) {
        wire_callbacks!(passwords, this, {
            on_toggle_popover(|| this.toggle_passwords_popover()),
            on_login(|server, email, password| {
                this.passwords_login(server.as_str(), email.as_str(), password.as_str())
            }),
            on_submit_two_factor(|provider, code| {
                this.passwords_submit_two_factor(provider, code.as_str())
            }),
            on_cancel_two_factor(|| this.passwords_cancel_two_factor()),
            on_unlock(|password| this.passwords_unlock(password.as_str())),
            on_sync(|| this.passwords_sync()),
            on_lock(|| this.passwords_lock()),
            on_logout(|| this.passwords_logout()),
            on_search(|query| this.passwords_search(query.as_str())),
            on_autofill(|id| this.passwords_autofill(id.as_str())),
            on_copy_username(|id| this.passwords_copy_username(id.as_str())),
            on_copy_password(|id| this.passwords_copy_password(id.as_str())),
            on_copy_totp(|id| this.passwords_copy_totp(id.as_str())),
        });
    }

    fn wire_image_viewer_callbacks(this: &Rc<Self>, iv: &ImageViewerLogic<'_>) {
        wire_callbacks!(iv, this, {
            on_rotate_cw(|| this.image_viewer_rotate(1)),
            on_rotate_ccw(|| this.image_viewer_rotate(-1)),
            on_flip_h(|| this.image_viewer_flip(true)),
            on_flip_v(|| this.image_viewer_flip(false)),
            on_cycle_bg(|| this.image_viewer_cycle_bg()),
            on_toggle_eyedropper(|| this.image_viewer_toggle_eyedropper()),
            on_hover_pixel(|x, y| this.image_viewer_hover_pixel(x, y)),
            on_pick_pixel(|x, y| this.image_viewer_pick_pixel(x, y)),
            on_toggle_exif(|| this.image_viewer_toggle_exif()),
            on_copy_image(|| this.image_viewer_copy_image()),
            on_save_image(|| this.image_viewer_save_image()),
            on_prev_image(|| this.image_viewer_step_sibling(-1)),
            on_next_image(|| this.image_viewer_step_sibling(1)),
            on_open_in_webview(|| this.image_viewer_open_in_webview()),
        });
    }

    fn wire_webview_callbacks(this: &Rc<Self>, webview: &WebviewLogic<'_>) {
        wire_callbacks!(webview, this, {
            on_theme(|_scheme| {
                let needs_os_refresh = {
                    let s = this.settings.borrow();
                    s.theme_scheme == "system" || s.accent_color == "system"
                };
                if needs_os_refresh {
                    this.apply_current_theme();
                }
            }),
            // The size arrives in physical pixels (`physical-length` in the .slint).
            on_resize(|width, height| {
                let scale = this.scale_factor();
                this.with_engine(|engine| engine.resize(width, height, scale));
            }),
            on_wheel(|event, x, y| {
                this.with_engine(|engine| engine.handle_wheel(&event, x, y));
            }),
            on_pointer(|event, x, y| {
                this.last_pointer.set((x, y));
                this.with_engine(|engine| engine.handle_pointer(&event, x, y));
            }),
            on_key_event(|event, is_pressed| {
                this.with_engine(|engine| engine.handle_key_event(&event, is_pressed));
            }),
            on_ime_preedit(|text| this.ime_preedit(text.as_str())),
            on_ime_commit(|text| this.ime_commit(text.as_str())),
        });
    }

    /// Writes the open-tabs session to the profile. Called periodically and
    /// on exit; history and bookmarks are saved the moment they change.
    pub fn save_all(&self) {
        self.flush_dirty_notes();
        self.save_all_workspace_sessions();
        self.save_open_windows();
    }

    /// Saves the active workspace's open-tabs session to the profile once the engine has started.
    pub(super) fn save_session(&self) {
        let workspace_id = self.active_workspace_id();
        self.save_workspace_session(&workspace_id);
    }

    /// Saves a single workspace's open-tabs session to the profile.
    pub(super) fn save_workspace_session(&self, workspace_id: &str) {
        let Some(profile) = &self.profile else {
            return;
        };
        // Without an engine no tab was ever opened; saving would wipe the last session.
        if self.engine.borrow().is_none() {
            return;
        }
        let shared = self.shared_tabs.borrow();
        if let Some(list) = shared.list(workspace_id) {
            let session = nitium_store::session::Session::from_tab_list_for(list, workspace_id);
            if let Err(err) = session.save(profile) {
                eprintln!("nitium: cannot save session for workspace {workspace_id}: {err}");
            }
        }
    }

    /// Saves every loaded workspace's open-tabs session to the profile.
    fn save_all_workspace_sessions(&self) {
        let Some(profile) = &self.profile else {
            return;
        };
        if self.engine.borrow().is_none() {
            return;
        }
        let shared = self.shared_tabs.borrow();
        for (workspace_id, list) in &shared.lists {
            if !shared.loaded.contains(workspace_id) {
                continue;
            }
            let session = nitium_store::session::Session::from_tab_list_for(list, workspace_id);
            if let Err(err) = session.save(profile) {
                eprintln!("nitium: cannot save session for workspace {workspace_id}: {err}");
            }
        }
    }

    // -- Shared helpers -----------------------------------------------------

    /// Runs `f` with a read-only reference to the active workspace's shared [`TabList`].
    pub(super) fn with_active_list<R>(&self, f: impl FnOnce(&TabList) -> R) -> R {
        let ws_id = self.active_workspace_id();
        let shared = self.shared_tabs.borrow();
        if let Some(list) = shared.list(&ws_id) {
            f(list)
        } else {
            let empty = TabList::new();
            f(&empty)
        }
    }

    /// Runs `f` with a mutable reference to the active workspace's shared [`TabList`].
    pub(super) fn with_active_list_mut<R>(&self, f: impl FnOnce(&mut TabList) -> R) -> R {
        let ws_id = self.active_workspace_id();
        let mut shared = self.shared_tabs.borrow_mut();
        f(shared.list_mut(&ws_id))
    }

    pub(super) fn active_tab_entry(&self) -> Option<TabEntry> {
        let id = self.active_tab_id()?;
        self.with_active_list(|list| list.get(id).cloned())
    }

    pub(super) fn is_active(&self, tab: TabId) -> bool {
        self.active_tab_id.get() == Some(tab)
    }

    pub(super) fn is_active_internal_page(&self) -> bool {
        self.active_internal_page.get().is_some()
            || self
                .active_tab_entry()
                .is_some_and(|e| input::is_internal_url(&e.url))
    }

    pub(super) fn with_engine(&self, f: impl FnOnce(&dyn WebEngine)) {
        if let Some(engine) = self.engine.borrow().as_deref() {
            f(engine);
        }
    }

    pub(super) fn with_web_engine(&self, f: impl FnOnce(&dyn WebEngine)) {
        if !self.is_active_internal_page() {
            self.with_engine(f);
        }
    }

    pub(super) fn scale_factor(&self) -> f32 {
        self.host.scale_factor()
    }

    /// Edits a tab's entry in the shared workspace tab list, mirrors changes to every window
    /// viewing that workspace, and refreshes the toolbar if it is the active tab.
    pub(super) fn update_row(&self, tab: TabId, edit: impl FnOnce(&mut TabEntry)) {
        let ws_id = {
            let mut shared = self.shared_tabs.borrow_mut();
            let Some(ws_id) = shared.workspace_of(tab) else {
                return;
            };
            shared.list_mut(&ws_id).update(tab, edit);
            ws_id
        };
        if self.active_workspace_id() == ws_id {
            self.refresh_tab_row_local(tab);
        }
        self.for_each_peer(|peer| {
            if peer.active_workspace_id() == ws_id {
                peer.refresh_tab_row_local(tab);
            }
        });
    }

    pub(super) fn refresh_tab_row_local(&self, tab: TabId) {
        let updated = self.with_active_list(|list| {
            list.index_of(tab)
                .map(|index| (index, self.to_tab_info(&list.entries()[index])))
        });
        if let Some((index, row)) = updated {
            let is_pinned = row.pinned;
            if index < self.tabs.row_count() {
                self.tabs.set_row_data(index, row);
            } else {
                self.rebuild_tabs_model();
            }
            if is_pinned {
                self.rebuild_sidebar_pinned_rows();
            }
            if self.is_active(tab) {
                self.sync_active(false);
            }
        }
    }

    /// Mirrors the active tab (or active built-in chrome page) into the toolbar, address bar
    /// and window title. The address is left alone while the user is typing unless `force_address`.
    pub(super) fn sync_active(&self, force_address: bool) {
        let Some(browser) = self.browser() else {
            return;
        };
        if let Some(page) = self.active_internal_page.get() {
            browser.set_active_tab_pinned(false);
            browser.set_can_go_back(false);
            browser.set_can_go_forward(false);
            browser.set_loading(false);
            browser.set_zoom_percent(zoom::percent(zoom::DEFAULT));
            browser.set_bookmarked(false);
            browser.set_window_title(format!("{} — Nitium", page.title()).into());
            if force_address || !browser.get_address_focused() {
                browser.set_address(page.url().into());
            }
            self.refresh_passwords_for_url(page.url());
            return;
        }
        let Some(entry) = self.active_tab_entry() else {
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
        self.refresh_passwords_for_url(&entry.url);
    }
}
