//! Favicon decoding, in-memory image cache, and tab-model synchronization.

use nitium_webview::controls::TabId;
use nitium_store::favicons;
use slint::{Image, Model, Rgba8Pixel, SharedPixelBuffer};

use crate::TabInfo;

use super::BrowserApp;

impl BrowserApp {
    // -- Favicons ------------------------------------------------------------

    pub(super) fn resolve_favicon(&self, url: &str) -> Option<Image> {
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

    pub(super) fn handle_favicon(&self, tab: TabId, width: u32, height: u32, rgba: Vec<u8>) {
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

}
