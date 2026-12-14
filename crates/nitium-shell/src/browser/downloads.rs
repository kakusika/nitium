//! Download manager: live in-flight tracking, history persistence, pause/resume/cancel,
//! and OS open/reveal integration.

use std::path::{Path, PathBuf};
use std::process::Command;

use nitium_core::input::InternalPage;
use nitium_core::time::format_relative_timestamp;
use nitium_core::unix_now;
use nitium_store::downloads::{DownloadStatus, DownloadsStore};
use nitium_webview::controls::TabId;
use slint::{ModelRc, VecModel};

use crate::DownloadItem;

use super::BrowserApp;

#[derive(Debug, Clone)]
pub(super) struct ActiveDownload {
    pub row_id: i64,
    pub tab: TabId,
    pub engine_id: u32,
    pub url: String,
    pub filename: String,
    pub path: PathBuf,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub paused: bool,
    pub started_at: u64,
}

/// Shared download manager coordinating live engine downloads and `downloads.db` history.
#[derive(Default)]
pub(super) struct DownloadManager {
    store: DownloadsStore,
    active: Vec<ActiveDownload>,
    next_temp_id: i64,
}

impl DownloadManager {
    pub fn new(store: DownloadsStore) -> Self {
        Self {
            store,
            active: Vec::new(),
            next_temp_id: -1,
        }
    }

    pub fn on_started(
        &mut self,
        tab: TabId,
        engine_id: u32,
        url: String,
        filename: String,
        path: PathBuf,
        total_bytes: Option<u64>,
    ) {
        let mut row_id = self.store.record_start(&url, &filename, &path, total_bytes);
        if row_id <= 0 {
            row_id = self.next_temp_id;
            self.next_temp_id -= 1;
        }
        self.active
            .retain(|d| !(d.tab == tab && d.engine_id == engine_id));
        self.active.insert(
            0,
            ActiveDownload {
                row_id,
                tab,
                engine_id,
                url,
                filename,
                path,
                received_bytes: 0,
                total_bytes: total_bytes.unwrap_or(0),
                paused: false,
                started_at: unix_now(),
            },
        );
    }

    pub fn on_progress(
        &mut self,
        tab: TabId,
        engine_id: u32,
        received_bytes: u64,
        total_bytes: Option<u64>,
    ) {
        if let Some(d) = self
            .active
            .iter_mut()
            .find(|d| d.tab == tab && d.engine_id == engine_id)
        {
            d.received_bytes = received_bytes;
            if let Some(total) = total_bytes {
                d.total_bytes = total;
            }
        }
    }

    pub fn on_finished(
        &mut self,
        tab: TabId,
        engine_id: u32,
        path: PathBuf,
        error: Option<String>,
    ) {
        if let Some(pos) = self
            .active
            .iter()
            .position(|d| d.tab == tab && d.engine_id == engine_id)
        {
            let d = self.active.remove(pos);
            let final_received = if error.is_none() && d.total_bytes > d.received_bytes {
                d.total_bytes
            } else {
                d.received_bytes
            };
            let final_total = d.total_bytes.max(final_received);
            self.store.mark_finished(
                d.row_id,
                &path,
                final_received,
                final_total,
                error.as_deref(),
            );
        }
    }

    pub fn on_cancelled(&mut self, tab: TabId, engine_id: u32) {
        if let Some(pos) = self
            .active
            .iter()
            .position(|d| d.tab == tab && d.engine_id == engine_id)
        {
            let d = self.active.remove(pos);
            self.store.mark_cancelled(d.row_id, d.received_bytes);
        }
    }

    pub fn find_active(&self, row_id: i64) -> Option<(TabId, u32)> {
        self.active
            .iter()
            .find(|d| d.row_id == row_id)
            .map(|d| (d.tab, d.engine_id))
    }

    pub fn set_paused(&mut self, row_id: i64, paused: bool) {
        if let Some(d) = self.active.iter_mut().find(|d| d.row_id == row_id) {
            d.paused = paused;
        }
    }

    pub fn remove(&mut self, row_id: i64) {
        self.active.retain(|d| d.row_id != row_id);
        if row_id > 0 {
            self.store.remove(row_id);
        }
    }

    pub fn clear_finished(&mut self) {
        self.store.clear_finished();
    }

    pub fn active_summary(&self) -> (i32, f32) {
        let count = self.active.len() as i32;
        if count == 0 {
            return (0, 0.0);
        }
        let mut received_sum = 0u64;
        let mut total_sum = 0u64;
        for d in &self.active {
            if d.total_bytes > 0 {
                received_sum = received_sum.saturating_add(d.received_bytes.min(d.total_bytes));
                total_sum = total_sum.saturating_add(d.total_bytes);
            }
        }
        let progress = if total_sum > 0 {
            (received_sum as f32 / total_sum as f32).clamp(0.0, 1.0)
        } else {
            -1.0
        };
        (count, progress)
    }

    pub fn build_items(&self, query: &str, limit: usize) -> Vec<DownloadItem> {
        let now = unix_now();
        let q = query.trim().to_lowercase();
        let mut out = Vec::new();
        let mut active_ids = std::collections::HashSet::new();

        for d in &self.active {
            active_ids.insert(d.row_id);
            if !q.is_empty()
                && !d.filename.to_lowercase().contains(&q)
                && !d.url.to_lowercase().contains(&q)
            {
                continue;
            }
            let status = if d.paused { "paused" } else { "in-progress" };
            let progress = if d.total_bytes > 0 {
                (d.received_bytes as f32 / d.total_bytes as f32).clamp(0.0, 1.0)
            } else {
                -1.0
            };
            let size_label = if d.total_bytes > 0 {
                format!(
                    "{} / {}",
                    format_bytes(d.received_bytes),
                    format_bytes(d.total_bytes)
                )
            } else {
                format_bytes(d.received_bytes)
            };
            out.push(DownloadItem {
                id: d.row_id as i32,
                filename: d.filename.as_str().into(),
                url: d.url.as_str().into(),
                path: d.path.to_string_lossy().as_ref().into(),
                status: status.into(),
                progress,
                size_label: size_label.into(),
                date_label: format_relative_timestamp(d.started_at, now).into(),
                error: Default::default(),
            });
            if out.len() >= limit {
                return out;
            }
        }

        for rec in self.store.list(query, limit + active_ids.len()) {
            if active_ids.contains(&rec.id) {
                continue;
            }
            let progress = match rec.status {
                DownloadStatus::Completed => 1.0,
                _ if rec.total_bytes > 0 => {
                    (rec.received_bytes as f32 / rec.total_bytes as f32).clamp(0.0, 1.0)
                }
                _ => 0.0,
            };
            let size_label = match rec.status {
                DownloadStatus::Completed => {
                    let bytes = rec.total_bytes.max(rec.received_bytes);
                    format_bytes(bytes)
                }
                _ if rec.total_bytes > 0 => format!(
                    "{} / {}",
                    format_bytes(rec.received_bytes),
                    format_bytes(rec.total_bytes)
                ),
                _ => format_bytes(rec.received_bytes),
            };
            out.push(DownloadItem {
                id: rec.id as i32,
                filename: rec.filename.as_str().into(),
                url: rec.url.as_str().into(),
                path: rec.path.to_string_lossy().as_ref().into(),
                status: rec.status.as_str().into(),
                progress,
                size_label: size_label.into(),
                date_label: format_relative_timestamp(rec.finished_at.unwrap_or(rec.started_at), now)
                    .into(),
                error: rec.error.as_deref().unwrap_or("").into(),
            });
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn open_path_in_os(path: &Path) {
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("open").arg(path).spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn();
    }
}

impl BrowserApp {
    pub(super) fn sync_downloads_ui_local(&self) {
        let Some(library) = self.library() else {
            return;
        };
        let mgr = self.downloads.borrow();
        let (active_count, aggregate_progress) = mgr.active_summary();
        library.set_downloads_active_count(active_count);
        library.set_downloads_aggregate_progress(aggregate_progress);
        let recent = mgr.build_items("", 8);
        library.set_downloads_recent(ModelRc::new(VecModel::from(recent)));
        if self
            .browser()
            .is_some_and(|b| b.get_active_page() == InternalPage::Downloads.id())
        {
            let filter = library.get_downloads_filter();
            let full = mgr.build_items(filter.as_str(), 200);
            library.set_downloads_list(ModelRc::new(VecModel::from(full)));
        }
    }

    pub(super) fn sync_downloads_ui(&self) {
        self.sync_downloads_ui_local();
        self.for_each_peer(BrowserApp::sync_downloads_ui_local);
    }

    pub(super) fn populate_downloads(&self, query: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let mgr = self.downloads.borrow();
        let items = mgr.build_items(query, 200);
        library.set_downloads_list(ModelRc::new(VecModel::from(items)));
        let (active_count, aggregate_progress) = mgr.active_summary();
        library.set_downloads_active_count(active_count);
        library.set_downloads_aggregate_progress(aggregate_progress);
        let recent = mgr.build_items("", 8);
        library.set_downloads_recent(ModelRc::new(VecModel::from(recent)));
    }

    pub(super) fn handle_download_started(
        &self,
        tab: TabId,
        id: u32,
        url: String,
        filename: String,
        path: PathBuf,
        total_bytes: Option<u64>,
    ) {
        self.downloads
            .borrow_mut()
            .on_started(tab, id, url, filename, path, total_bytes);
        self.sync_downloads_ui();
        if let Some(library) = self.library() {
            library.set_downloads_popover_open(true);
        }
    }

    pub(super) fn handle_download_progress(
        &self,
        tab: TabId,
        id: u32,
        received_bytes: u64,
        total_bytes: Option<u64>,
    ) {
        self.downloads
            .borrow_mut()
            .on_progress(tab, id, received_bytes, total_bytes);
        self.sync_downloads_ui();
    }

    pub(super) fn handle_download_finished(
        &self,
        tab: TabId,
        id: u32,
        path: PathBuf,
        error: Option<String>,
    ) {
        self.downloads
            .borrow_mut()
            .on_finished(tab, id, path, error);
        self.sync_downloads_ui();
    }

    pub(super) fn handle_download_cancelled(&self, tab: TabId, id: u32) {
        self.downloads.borrow_mut().on_cancelled(tab, id);
        self.sync_downloads_ui();
    }

    pub(super) fn toggle_downloads_popover(&self) {
        let Some(library) = self.library() else {
            return;
        };
        let open = !library.get_downloads_popover_open();
        library.set_downloads_popover_open(open);
        if open {
            self.sync_downloads_ui();
        }
    }

    pub(super) fn pause_download(&self, row_id: i32) {
        let target = {
            let mut mgr = self.downloads.borrow_mut();
            let t = mgr.find_active(i64::from(row_id));
            if t.is_some() {
                mgr.set_paused(i64::from(row_id), true);
            }
            t
        };
        if let Some((tab, engine_id)) = target {
            self.with_engine(|engine| engine.pause_download(tab, engine_id));
            self.sync_downloads_ui();
        }
    }

    pub(super) fn resume_download(&self, row_id: i32) {
        let target = {
            let mut mgr = self.downloads.borrow_mut();
            let t = mgr.find_active(i64::from(row_id));
            if t.is_some() {
                mgr.set_paused(i64::from(row_id), false);
            }
            t
        };
        if let Some((tab, engine_id)) = target {
            self.with_engine(|engine| engine.resume_download(tab, engine_id));
            self.sync_downloads_ui();
        }
    }

    pub(super) fn cancel_download(&self, row_id: i32) {
        let target = self.downloads.borrow().find_active(i64::from(row_id));
        if let Some((tab, engine_id)) = target {
            self.with_engine(|engine| engine.cancel_download(tab, engine_id));
        }
    }

    pub(super) fn open_download_file(&self, path: &str) {
        let p = Path::new(path);
        if p.exists() {
            open_path_in_os(p);
        }
    }

    pub(super) fn reveal_download_folder(&self, path: &str) {
        let p = Path::new(path);
        if let Some(parent) = p.parent()
            && parent.exists()
        {
            open_path_in_os(parent);
        } else if p.exists() {
            open_path_in_os(p);
        }
    }

    pub(super) fn remove_download(&self, row_id: i32) {
        self.downloads.borrow_mut().remove(i64::from(row_id));
        self.sync_downloads_ui();
    }

    pub(super) fn clear_downloads(&self) {
        self.downloads.borrow_mut().clear_finished();
        self.sync_downloads_ui();
    }

    pub(super) fn resolved_download_dir(&self) -> Option<PathBuf> {
        let custom = self.settings.borrow().download_dir.trim().to_string();
        if !custom.is_empty() {
            Some(PathBuf::from(custom))
        } else {
            None
        }
    }

    pub(super) fn set_download_dir(&self, dir: &str) {
        let trimmed = dir.trim().to_string();
        self.settings.borrow_mut().download_dir = trimmed.clone();
        self.persist_settings("Saved.");
        let dir_opt = if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        };
        self.with_engine(|engine| engine.set_download_dir(dir_opt));
    }

    pub(super) fn browse_download_dir(&self) {
        let weak = self.weak_self.clone();
        let req = nitium_webview::controls::FileRequest {
            multiple: false,
            directories: true,
            extensions: Vec::new(),
        };
        (self.host.pick_files)(
            req,
            Box::new(move |paths| {
                if let Some(dir) = paths.into_iter().next()
                    && let Some(this) = weak.upgrade()
                {
                    this.set_download_dir(&dir.to_string_lossy());
                }
            }),
        );
    }
}
