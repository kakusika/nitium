//! Pure tab-strip model: open tabs, active selection, relative/indexed switching,
//! and the recently-closed URL stack.

use crate::controls::TabId;
use crate::input;
use crate::session::{DEFAULT_WORKSPACE_ID, Session, SessionTab};

const MAX_CLOSED_TABS: usize = 25;

/// State of a single open tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub id: TabId,
    pub title: String,
    pub url: String,
    pub loading: bool,
    pub active: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// Whether this tab's web engine WebView has been created.
    pub loaded: bool,
    /// Home URL when this tab is pinned (Arc/Zen style); `None` for normal tabs.
    pub pinned_home_url: Option<String>,
    /// User-edited display title for this tab in the current workspace.
    pub custom_title: Option<String>,
    /// User-edited workspace-scoped note for this tab.
    pub note: Option<String>,
}

impl TabEntry {
    pub fn new(id: TabId, url: impl Into<String>) -> Self {
        Self {
            id,
            title: String::new(),
            url: url.into(),
            loading: false,
            active: false,
            can_go_back: false,
            can_go_forward: false,
            loaded: true,
            pinned_home_url: None,
            custom_title: None,
            note: None,
        }
    }

    pub fn new_lazy(id: TabId, url: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id,
            title: title.into(),
            url: url.into(),
            loading: false,
            active: false,
            can_go_back: false,
            can_go_forward: false,
            loaded: false,
            pinned_home_url: None,
            custom_title: None,
            note: None,
        }
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned_home_url.is_some()
    }
}

/// What happened when a tab was pinned or unpinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinOutcome {
    Pinned { from: usize, to: usize },
    Unpinned { from: usize, to: usize },
}

/// What happened when a tab was closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The tab was not found.
    NotFound,
    /// The last remaining tab was closed (the browser should exit).
    LastClosed,
    /// A background tab was closed; the active tab did not change.
    StayedActive,
    /// The active tab was closed; `next` should now be selected.
    SelectNext(TabId),
    /// A pinned tab was closed while navigated away from its home URL; reset it to `home_url`.
    ResetPinned { id: TabId, home_url: String },
    /// A pinned tab was closed while already at its home URL; keep it open.
    PinnedAtHome(TabId),
}

/// Ordered list of open tabs plus the stack of recently closed web URLs.
#[derive(Debug, Default, Clone)]
pub struct TabList {
    tabs: Vec<TabEntry>,
    closed_urls: Vec<String>,
}

impl TabList {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn entries(&self) -> &[TabEntry] {
        &self.tabs
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn get(&self, id: TabId) -> Option<&TabEntry> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn active_index(&self) -> Option<usize> {
        self.tabs.iter().position(|t| t.active)
    }

    pub fn active(&self) -> Option<&TabEntry> {
        self.tabs.iter().find(|t| t.active)
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active().map(|t| t.id)
    }

    pub fn is_active(&self, id: TabId) -> bool {
        self.get(id).is_some_and(|t| t.active)
    }

    /// Appends a new inactive tab at the end of the strip.
    pub fn push(&mut self, id: TabId, url: impl Into<String>) {
        self.tabs.push(TabEntry::new(id, url));
    }

    /// Appends an unloaded lazy tab (title and URL known, WebView not yet created).
    pub fn push_lazy(&mut self, id: TabId, url: impl Into<String>, title: impl Into<String>) {
        self.tabs.push(TabEntry::new_lazy(id, url, title));
    }

    /// Returns the number of leading pinned tabs.
    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.is_pinned()).count()
    }

    /// Inserts a loaded pinned tab at the end of the pinned section and returns its index.
    pub fn push_pinned(&mut self, id: TabId, url: &str, home_url: &str) -> usize {
        let index = self.pinned_count();
        let mut entry = TabEntry::new(id, url);
        entry.pinned_home_url = Some(home_url.to_string());
        self.tabs.insert(index, entry);
        index
    }

    /// Inserts an unloaded lazy pinned tab at the end of the pinned section and returns its index.
    pub fn push_lazy_pinned(
        &mut self,
        id: TabId,
        url: &str,
        title: &str,
        home_url: &str,
    ) -> usize {
        let index = self.pinned_count();
        let mut entry = TabEntry::new_lazy(id, url, title);
        entry.pinned_home_url = Some(home_url.to_string());
        self.tabs.insert(index, entry);
        index
    }

    /// Pins or unpins `id`, keeping pinned tabs grouped at the front of the strip.
    ///
    /// Pinning requires a web URL and records the URL without fragment as the pinned home URL.
    pub fn toggle_pin(&mut self, id: TabId) -> Option<PinOutcome> {
        let from = self.index_of(id)?;
        if self.tabs[from].is_pinned() {
            let pinned = self.pinned_count();
            let to = if from < pinned { pinned - 1 } else { from };
            let mut tab = self.tabs.remove(from);
            tab.pinned_home_url = None;
            let to = to.min(self.tabs.len());
            self.tabs.insert(to, tab);
            Some(PinOutcome::Unpinned { from, to })
        } else {
            if !input::is_pinnable_url(&self.tabs[from].url) {
                return None;
            }
            let home_url = input::without_fragment(&self.tabs[from].url).to_string();
            let to = self.pinned_count();
            let mut tab = self.tabs.remove(from);
            tab.pinned_home_url = Some(home_url);
            let to = to.min(self.tabs.len());
            self.tabs.insert(to, tab);
            Some(PinOutcome::Pinned { from, to })
        }
    }

    pub fn is_loaded(&self, id: TabId) -> bool {
        self.get(id).is_some_and(|t| t.loaded)
    }

    pub fn mark_loaded(&mut self, id: TabId) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.loaded = true;
        }
    }

    /// Replaces the tab id (e.g. upgrading a placeholder id to a live engine id).
    pub fn replace_id(&mut self, old_id: TabId, new_id: TabId) -> bool {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == old_id) {
            tab.id = new_id;
            true
        } else {
            false
        }
    }

    /// Returns the `TabId` of the first open tab showing `page`, if any.
    pub fn find_internal_page(&self, page: input::InternalPage) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|t| input::InternalPage::from_url(&t.url) == Some(page))
            .map(|t| t.id)
    }

    /// Returns the `TabId` of the first open tab showing `url`, if any.
    pub fn find_by_url(&self, url: &str) -> Option<TabId> {
        let target = url.trim().trim_end_matches('/');
        self.tabs
            .iter()
            .find(|t| t.url.trim().trim_end_matches('/').eq_ignore_ascii_case(target))
            .map(|t| t.id)
    }

    /// Converts tab `id` in place into an unloaded note tab (`nitium://note/<id>`).
    pub fn convert_to_note(
        &mut self,
        id: TabId,
        new_id: Option<TabId>,
        url: impl Into<String>,
        title: impl Into<String>,
    ) -> Option<(usize, &TabEntry)> {
        let index = self.index_of(id)?;
        let tab = &mut self.tabs[index];
        if let Some(nid) = new_id {
            tab.id = nid;
        }
        tab.url = url.into();
        tab.title = title.into();
        tab.loading = false;
        tab.can_go_back = false;
        tab.can_go_forward = false;
        tab.loaded = false;
        Some((index, &self.tabs[index]))
    }

    /// Converts tab `id` in place into an unloaded internal page tab.
    /// Pass `new_id = Some(...)` when detaching a live engine `TabId` to a lazy/internal id.
    pub fn convert_to_internal(
        &mut self,
        id: TabId,
        new_id: Option<TabId>,
        page: input::InternalPage,
    ) -> Option<(usize, &TabEntry)> {
        let index = self.index_of(id)?;
        let tab = &mut self.tabs[index];
        if let Some(nid) = new_id {
            tab.id = nid;
        }
        tab.url = page.url().to_string();
        tab.title = page.title().to_string();
        tab.loading = false;
        tab.can_go_back = false;
        tab.can_go_forward = false;
        tab.loaded = false;
        Some((index, &self.tabs[index]))
    }

    /// Converts an unloaded tab `old_id` (e.g. an internal page or lazy tab) into a
    /// loaded web tab backed by `live_id` navigating to `url`.
    pub fn convert_to_web(
        &mut self,
        old_id: TabId,
        live_id: TabId,
        url: impl Into<String>,
    ) -> Option<(usize, &TabEntry)> {
        let index = self.index_of(old_id)?;
        let tab = &mut self.tabs[index];
        tab.id = live_id;
        tab.url = url.into();
        tab.title.clear();
        tab.loading = false;
        tab.can_go_back = false;
        tab.can_go_forward = false;
        tab.loaded = true;
        Some((index, &self.tabs[index]))
    }

    /// Discards a loaded, inactive, unpinned web tab back into an unloaded lazy tab,
    /// preserving its `title` and `url` while replacing its live engine `TabId` with `lazy_id`.
    /// Returns the tab's index if it was eligible and discarded.
    pub fn discard_to_lazy(&mut self, id: TabId, lazy_id: TabId) -> Option<usize> {
        let index = self.index_of(id)?;
        let tab = &mut self.tabs[index];
        if !tab.loaded || tab.active || tab.is_pinned() || tab.url.is_empty() {
            return None;
        }
        tab.id = lazy_id;
        tab.loaded = false;
        tab.loading = false;
        tab.can_go_back = false;
        tab.can_go_forward = false;
        Some(index)
    }

    /// Marks `id` as the active tab and clears `active` on all others.
    /// Returns the index of `id` if it exists.
    pub fn select(&mut self, id: TabId) -> Option<usize> {
        let index = self.index_of(id)?;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.active = i == index;
        }
        Some(index)
    }

    /// Mutates the tab `id` in place and returns its index and updated state.
    pub fn update(&mut self, id: TabId, edit: impl FnOnce(&mut TabEntry)) -> Option<(usize, &TabEntry)> {
        let index = self.index_of(id)?;
        edit(&mut self.tabs[index]);
        Some((index, &self.tabs[index]))
    }

    /// Removes `id`, records its URL on the closed-tab stack if it is a web URL,
    /// and reports what the caller should do next.
    ///
    /// Pinned tabs are never removed by `close`: if navigated away from their home URL,
    /// `ResetPinned` is returned; otherwise `PinnedAtHome` is returned.
    pub fn close(&mut self, id: TabId) -> CloseOutcome {
        let Some(index) = self.index_of(id) else {
            return CloseOutcome::NotFound;
        };
        if let Some(home_url) = self.tabs[index].pinned_home_url.clone() {
            if input::without_fragment(&self.tabs[index].url) != input::without_fragment(&home_url)
            {
                return CloseOutcome::ResetPinned { id, home_url };
            }
            return CloseOutcome::PinnedAtHome(id);
        }
        let removed = self.tabs.remove(index);
        if input::is_web_url(&removed.url) {
            self.closed_urls.push(removed.url);
            if self.closed_urls.len() > MAX_CLOSED_TABS {
                self.closed_urls.remove(0);
            }
        }
        if self.tabs.is_empty() {
            return CloseOutcome::LastClosed;
        }
        if removed.active {
            let next_index = index.min(self.tabs.len() - 1);
            CloseOutcome::SelectNext(self.tabs[next_index].id)
        } else {
            CloseOutcome::StayedActive
        }
    }

    /// Returns the `TabId` at `(active + delta) mod len`, wrapping around.
    pub fn relative_id(&self, delta: isize) -> Option<TabId> {
        let count = self.tabs.len() as isize;
        let active = self.active_index()? as isize;
        let next = (active + delta).rem_euclid(count) as usize;
        self.tabs.get(next).map(|t| t.id)
    }

    /// Returns the `TabId` at zero-based display `index`.
    pub fn id_at(&self, index: usize) -> Option<TabId> {
        self.tabs.get(index).map(|t| t.id)
    }

    /// Returns the `TabId` of the last tab in the strip.
    pub fn last_id(&self) -> Option<TabId> {
        self.tabs.last().map(|t| t.id)
    }

    /// Pops the most recently closed web URL, if any.
    pub fn pop_closed_url(&mut self) -> Option<String> {
        self.closed_urls.pop()
    }

    /// Restores the recently-closed web URL stack (oldest first, most recent last),
    /// retaining only web URLs and keeping at most the last `MAX_CLOSED_TABS` entries.
    pub fn restore_closed_urls(&mut self, urls: impl IntoIterator<Item = String>) {
        self.closed_urls.clear();
        self.closed_urls
            .extend(urls.into_iter().filter(|u| input::is_web_url(u)));
        if self.closed_urls.len() > MAX_CLOSED_TABS {
            let excess = self.closed_urls.len() - MAX_CLOSED_TABS;
            self.closed_urls.drain(..excess);
        }
    }

    /// Builds a persistent [`Session`] snapshot of the current tabs including titles,
    /// pinned home URLs, and the recently-closed URL stack for the default workspace.
    pub fn to_session(&self) -> Session {
        self.to_session_for(DEFAULT_WORKSPACE_ID)
    }

    pub fn set_tab_meta(
        &mut self,
        id: TabId,
        custom_title: Option<String>,
        note: Option<String>,
    ) -> bool {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return false;
        };
        tab.custom_title = custom_title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        tab.note = note
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        true
    }

    /// Reorders `id` to the slot of `target_id` when both tabs belong to the same
    /// section (both pinned or both unpinned).
    pub fn move_tab(&mut self, id: TabId, target_id: TabId) -> bool {
        if id == target_id {
            return false;
        }
        let Some(from) = self.index_of(id) else {
            return false;
        };
        let Some(to) = self.index_of(target_id) else {
            return false;
        };
        if self.tabs[from].is_pinned() != self.tabs[to].is_pinned() {
            return false;
        }
        let item = self.tabs.remove(from);
        self.tabs.insert(to, item);
        true
    }

    /// Builds a persistent [`Session`] snapshot for `workspace_id`, preserving titles,
    /// pinned home URLs, custom titles/notes, active selection, and recently-closed URLs.
    pub fn to_session_for(&self, workspace_id: &str) -> Session {
        let active_raw = self.active_index().unwrap_or(0);
        let mut kept = Vec::new();
        let mut new_active = None;
        for (index, tab) in self.tabs.iter().enumerate() {
            if !input::is_web_url(&tab.url) {
                continue;
            }
            if index <= active_raw {
                new_active = Some(kept.len());
            }
            kept.push(SessionTab {
                url: tab.url.clone(),
                title: tab.title.clone(),
                pinned_home_url: tab.pinned_home_url.clone(),
                custom_title: tab.custom_title.clone(),
                note: tab.note.clone(),
            });
        }
        let active = new_active.unwrap_or(0).min(kept.len().saturating_sub(1));
        Session {
            workspace_id: workspace_id.to_string(),
            tabs: kept,
            active,
            closed_urls: Vec::new(),
        }
        .with_closed_urls(self.closed_urls.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_active_tab_picks_right_neighbour_or_left_at_end() {
        let mut list = TabList::new();
        list.push(10, "https://a.example/");
        list.push(20, "https://b.example/");
        list.push(30, "https://c.example/");
        list.select(20);

        assert_eq!(list.close(20), CloseOutcome::SelectNext(30));
        list.select(30);
        assert_eq!(list.close(30), CloseOutcome::SelectNext(10));
        list.select(10);
        assert_eq!(list.close(10), CloseOutcome::LastClosed);
    }

    #[test]
    fn relative_selection_wraps_around() {
        let mut list = TabList::new();
        list.push(1, "https://a.example/");
        list.push(2, "https://b.example/");
        list.push(3, "https://c.example/");
        list.select(1);

        assert_eq!(list.relative_id(-1), Some(3));
        assert_eq!(list.relative_id(1), Some(2));
        list.select(3);
        assert_eq!(list.relative_id(1), Some(1));
    }

    #[test]
    fn reopen_stack_is_lifo_and_ignores_blank_tabs() {
        let mut list = TabList::new();
        list.push(1, "about:blank");
        list.push(2, "https://first.example/");
        list.push(3, "https://second.example/");

        list.close(1);
        list.close(2);
        list.close(3);

        assert_eq!(list.pop_closed_url().as_deref(), Some("https://second.example/"));
        assert_eq!(list.pop_closed_url().as_deref(), Some("https://first.example/"));
        assert_eq!(list.pop_closed_url(), None);
    }

    #[test]
    fn lazy_tab_lifecycle() {
        let mut list = TabList::new();
        list.push_lazy(100, "https://lazy.example/", "Lazy Page");
        assert!(!list.is_loaded(100));
        assert_eq!(list.get(100).unwrap().title, "Lazy Page");

        list.mark_loaded(100);
        assert!(list.is_loaded(100));

        assert!(list.replace_id(100, 200));
        assert_eq!(list.get(200).unwrap().title, "Lazy Page");
        assert!(!list.replace_id(999, 300));
    }

    #[test]
    fn session_stores_titles() {
        let mut list = TabList::new();
        list.push_lazy(1, "https://a.test/", "Page Alpha");
        list.push_lazy(2, "https://b.test/", "Page Beta");
        list.select(2);

        let session = list.to_session();
        assert_eq!(session.tabs.len(), 2);
        assert_eq!(session.tabs[0].title, "Page Alpha");
        assert_eq!(session.tabs[1].title, "Page Beta");
        assert_eq!(session.active, 1);
    }

    #[test]
    fn to_session_and_restore_closed_urls_round_trip() {
        let mut list = TabList::new();
        list.push(1, "https://open.test/");
        list.push(2, "https://first-closed.test/");
        list.push(3, "https://second-closed.test/");
        list.select(1);

        list.close(2);
        list.close(3);

        let session = list.to_session();
        assert_eq!(
            session.closed_urls,
            vec![
                "https://first-closed.test/".to_string(),
                "https://second-closed.test/".to_string(),
            ]
        );

        let mut restored = TabList::new();
        restored.restore_closed_urls(session.closed_urls);
        assert_eq!(
            restored.pop_closed_url().as_deref(),
            Some("https://second-closed.test/")
        );
        assert_eq!(
            restored.pop_closed_url().as_deref(),
            Some("https://first-closed.test/")
        );
        assert_eq!(restored.pop_closed_url(), None);

        // Non-web URLs are filtered and only the last MAX_CLOSED_TABS entries are retained.
        let mut overflow: Vec<String> = (0..(MAX_CLOSED_TABS + 5))
            .map(|i| format!("https://example.test/{i}"))
            .collect();
        overflow.push("about:blank".to_string());
        restored.restore_closed_urls(overflow);
        assert_eq!(
            restored.pop_closed_url().as_deref(),
            Some(format!("https://example.test/{}", MAX_CLOSED_TABS + 4).as_str())
        );
        for _ in 1..MAX_CLOSED_TABS {
            assert!(restored.pop_closed_url().is_some());
        }
        assert_eq!(restored.pop_closed_url(), None);
    }

    #[test]
    fn internal_page_conversion_round_trip() {
        let mut list = TabList::new();
        list.push(1, "https://example.com/");
        list.update(1, |e| {
            e.title = "Example".into();
            e.loading = true;
            e.can_go_back = true;
            e.can_go_forward = true;
        });
        list.select(1);

        assert_eq!(list.find_internal_page(input::InternalPage::Settings), None);

        // Convert live web tab to internal Settings tab.
        let (idx, entry) = list
            .convert_to_internal(1, Some(1_000_000), input::InternalPage::Settings)
            .expect("tab exists");
        assert_eq!(idx, 0);
        assert_eq!(entry.id, 1_000_000);
        assert_eq!(entry.url, "nitium://settings");
        assert_eq!(entry.title, "Settings");
        assert!(!entry.loaded);
        assert!(!entry.loading);
        assert!(!entry.can_go_back);
        assert!(!entry.can_go_forward);
        assert!(entry.active);
        assert_eq!(
            list.find_internal_page(input::InternalPage::Settings),
            Some(1_000_000)
        );

        // Switch internal tab in place to History without changing lazy id.
        let (_, entry) = list
            .convert_to_internal(1_000_000, None, input::InternalPage::History)
            .expect("tab exists");
        assert_eq!(entry.id, 1_000_000);
        assert_eq!(entry.url, "nitium://history");
        assert_eq!(entry.title, "History");
        assert!(!entry.loaded);

        // Convert internal tab back to a live web tab.
        let (_, entry) = list
            .convert_to_web(1_000_000, 42, "https://servo.org/")
            .expect("tab exists");
        assert_eq!(entry.id, 42);
        assert_eq!(entry.url, "https://servo.org/");
        assert_eq!(entry.title, "");
        assert!(entry.loaded);
        assert!(entry.active);
        assert_eq!(list.find_internal_page(input::InternalPage::History), None);
    }

    #[test]
    fn toggle_pin_orders_pinned_tabs_at_front_and_strips_fragment() {
        let mut list = TabList::new();
        list.push(1, "about:blank");
        list.push(2, "https://alpha.test/page#section");
        list.push(3, "https://beta.test/");
        list.push(4, "https://gamma.test/");

        // Non-web URLs cannot be pinned.
        assert_eq!(list.toggle_pin(1), None);
        assert_eq!(list.pinned_count(), 0);
        assert_eq!(list.toggle_pin(999), None);

        // Pin tab 2 (index 1 -> 0).
        assert_eq!(list.toggle_pin(2), Some(PinOutcome::Pinned { from: 1, to: 0 }));
        assert_eq!(list.pinned_count(), 1);
        assert!(list.get(2).unwrap().is_pinned());
        assert_eq!(
            list.get(2).unwrap().pinned_home_url.as_deref(),
            Some("https://alpha.test/page")
        );

        // Pin tab 4 (index 3 -> 1).
        assert_eq!(list.toggle_pin(4), Some(PinOutcome::Pinned { from: 3, to: 1 }));
        assert_eq!(list.pinned_count(), 2);
        let ids: Vec<TabId> = list.entries().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![2, 4, 1, 3]);

        // Unpin tab 2 (index 0 -> 1, right after remaining pinned tab 4).
        assert_eq!(
            list.toggle_pin(2),
            Some(PinOutcome::Unpinned { from: 0, to: 1 })
        );
        assert_eq!(list.pinned_count(), 1);
        assert!(!list.get(2).unwrap().is_pinned());
        assert_eq!(list.get(2).unwrap().pinned_home_url, None);
        let ids: Vec<TabId> = list.entries().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![4, 2, 1, 3]);

        // Unpin last remaining pinned tab 4 (index 0 -> 0).
        assert_eq!(
            list.toggle_pin(4),
            Some(PinOutcome::Unpinned { from: 0, to: 0 })
        );
        assert_eq!(list.pinned_count(), 0);
    }

    #[test]
    fn push_pinned_and_push_lazy_pinned_insert_at_pinned_boundary() {
        let mut list = TabList::new();
        list.push(1, "https://normal.test/");

        let idx1 = list.push_pinned(2, "https://one.test/inbox", "https://one.test/");
        let idx2 = list.push_lazy_pinned(3, "https://two.test/", "Two", "https://two.test/");

        assert_eq!(idx1, 0);
        assert_eq!(idx2, 1);
        assert_eq!(list.pinned_count(), 2);
        assert!(list.is_loaded(2));
        assert!(!list.is_loaded(3));
        assert_eq!(list.get(3).unwrap().title, "Two");
        let ids: Vec<TabId> = list.entries().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![2, 3, 1]);
    }

    #[test]
    fn close_pinned_tab_resets_when_away_and_stays_when_at_home() {
        let mut list = TabList::new();
        list.push_pinned(1, "https://mail.test/inbox", "https://mail.test/");
        list.push(2, "https://normal.test/");
        list.select(1);

        // Navigated away from home URL -> ResetPinned, tab stays in strip and not recorded closed.
        assert_eq!(
            list.close(1),
            CloseOutcome::ResetPinned {
                id: 1,
                home_url: "https://mail.test/".to_string()
            }
        );
        assert_eq!(list.len(), 2);
        assert_eq!(list.pop_closed_url(), None);

        // Navigate back to home (differing only by fragment) -> PinnedAtHome.
        list.update(1, |t| t.url = "https://mail.test/#unread".to_string());
        assert_eq!(list.close(1), CloseOutcome::PinnedAtHome(1));
        assert_eq!(list.len(), 2);
        assert_eq!(list.pop_closed_url(), None);
    }

    #[test]
    fn to_session_for_preserves_pinned_home_url_and_workspace_id() {
        let mut list = TabList::new();
        list.push_lazy_pinned(1, "https://mail.test/inbox", "Mail", "https://mail.test/");
        list.push(2, "about:blank");
        list.push_lazy(3, "https://docs.test/", "Docs");
        list.push(4, "https://closed.test/");
        list.select(3);
        list.close(4);

        let session = list.to_session_for("work");
        assert_eq!(session.workspace_id, "work");
        assert_eq!(session.active, 1);
        assert_eq!(
            session.tabs,
            vec![
                SessionTab::pinned("https://mail.test/inbox", "Mail", "https://mail.test/"),
                SessionTab::new("https://docs.test/", "Docs"),
            ]
        );
        assert_eq!(session.closed_urls, vec!["https://closed.test/".to_string()]);
    }

    #[test]
    fn discard_to_lazy_only_discards_inactive_unpinned_loaded_tabs() {
        let mut list = TabList::new();
        list.push(1, "https://active.test/");
        list.push(2, "https://bg.test/");
        list.push(3, "https://pinned.test/");
        list.update(2, |t| t.title = "Background".into());
        list.toggle_pin(3);
        list.select(1);

        // Active tab and pinned tab must not be discarded.
        assert_eq!(list.discard_to_lazy(1, 1001), None);
        assert_eq!(list.discard_to_lazy(3, 1003), None);

        // Inactive unpinned loaded tab is discarded with title and URL preserved.
        let idx = list.discard_to_lazy(2, 1002).expect("discarded");
        let tab = &list.entries()[idx];
        assert_eq!(tab.id, 1002);
        assert!(!tab.loaded);
        assert_eq!(tab.url, "https://bg.test/");
        assert_eq!(tab.title, "Background");

        // Already-unloaded tab is not discarded again.
        assert_eq!(list.discard_to_lazy(1002, 1004), None);
    }
}
