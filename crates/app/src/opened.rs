//! Opening one file from File Explorer ("Open with" / double-click): the file
//! shows in the viewer at once, then its folder fills in so the arrow keys
//! step through the neighbours.
//!
//! The folder is its own view (`View::Opened`) with its own item list. Its
//! items are not in the library index, so they get session ids that are
//! negative and can never collide with SQLite row ids; an id is kept per path
//! so thumbnails and the viewer stay on the same item when the list is
//! replaced.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use gallery_core::opened;
use gallery_core::MediaItem;

use crate::app::{post, App, View, NAV_OPENED};
use crate::util;

#[derive(Default)]
pub struct OpenedState {
    pub items: Arc<Vec<MediaItem>>,
    ids: HashMap<String, i64>,
    last_id: i64,
    /// The file the user opened (kept in the list even if the folder
    /// listing would hide it, e.g. a hidden file).
    file: Option<MediaItem>,
}

/// Case-insensitive, slash-agnostic key for a path (Windows file names).
fn key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

impl OpenedState {
    fn id_for(&mut self, path: &Path) -> i64 {
        let next = self.last_id - 1;
        let id = *self.ids.entry(key(path)).or_insert(next);
        self.last_id = self.last_id.min(id);
        id
    }

    pub fn clear(&mut self) {
        *self = OpenedState::default();
    }

    pub fn remove(&mut self, id: i64) {
        if self.items.iter().any(|i| i.id == id) {
            self.items = Arc::new(self.items.iter().filter(|i| i.id != id).cloned().collect());
        }
        if self.file.as_ref().is_some_and(|f| f.id == id) {
            self.file = None;
        }
    }

    /// Replace the list with `listing` (ids assigned here) plus the opened file.
    fn set_listing(&mut self, mut listing: Vec<MediaItem>) {
        if let Some(file) = &self.file {
            if !listing.iter().any(|i| key(&i.path) == key(&file.path)) {
                listing.push(file.clone());
            }
        }
        for item in &mut listing {
            item.id = self.id_for(&item.path);
        }
        listing.sort_by_cached_key(|i| key(&i.path));
        self.items = Arc::new(listing);
    }
}

impl App {
    /// Show `file` in the viewer straight away and list its folder in the background.
    pub fn open_file(&self, file: PathBuf) {
        let started = std::time::Instant::now();
        let Some(ui) = self.ui.upgrade() else { return };
        let file = std::path::absolute(&file).unwrap_or(file);
        let provider = self.platform.metadata_provider();
        let (Some(mut item), Some(dir)) = (opened::item_for_file(&file, &*provider), file.parent().map(Path::to_path_buf)) else {
            self.show_error(format!("Instant Gallery can't open {}", util::file_name(&file)));
            self.start_pending_scan();
            return;
        };
        {
            let mut st = self.opened.borrow_mut();
            item.id = st.id_for(&item.path);
            st.file = Some(item.clone());
            st.items = Arc::new(vec![item]);
        }
        *self.view.borrow_mut() = View::Opened(dir.clone());
        ui.set_selected_nav(NAV_OPENED);
        ui.set_settings_open(false);
        self.regroup(false);
        self.show_viewer_at(0);
        log::info!(
            "opened {} in the viewer: {:?} for the item, {:?} since the process started",
            file.display(),
            started.elapsed(),
            util::since_start()
        );

        // The rest of the folder, off the UI thread.
        let (listing_dir, platform) = (dir.clone(), self.platform);
        let spawned = thread::Builder::new().name("ig-open-folder".into()).spawn(move || {
            let t = std::time::Instant::now();
            let items = opened::load_folder(&listing_dir, &*platform.metadata_provider());
            log::info!("opened folder: {} items listed in {:?}", items.len(), t.elapsed());
            post(move |app| app.on_opened_folder(&dir, items));
        });
        if let Err(e) = spawned {
            log::warn!("could not list the folder: {e}");
        }
    }

    /// The folder listing arrived: swap it in without disturbing the viewer.
    fn on_opened_folder(&self, dir: &Path, items: Vec<MediaItem>) {
        let current = matches!(&*self.view.borrow(), View::Opened(d) if key(d) == key(dir));
        if !current {
            return; // the user already went to the library
        }
        self.opened.borrow_mut().set_listing(items);
        // Re-points the viewer (by id) and refreshes "n of m" and the arrows.
        self.regroup(true);
        if self.viewer_is_open() {
            let (flat, id) = {
                let v = self.viewer.borrow();
                (v.flat, v.id)
            };
            if let (Some(ui), Some(item)) = (self.ui.upgrade(), self.grid.item_at(flat)) {
                if item.id == id {
                    self.queue_decodes(&ui, flat, &item, true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gallery_core::{MediaKind, Metadata};

    fn item(path: &str) -> MediaItem {
        MediaItem {
            id: 0,
            path: PathBuf::from(path),
            kind: MediaKind::Photo,
            size: 1,
            modified: 1,
            created: 1,
            favorite: false,
            meta: Metadata::default(),
        }
    }

    #[test]
    fn ids_are_negative_unique_and_stable_per_path() {
        let mut st = OpenedState::default();
        let a = st.id_for(Path::new(r"C:\P\a.jpg"));
        let b = st.id_for(Path::new(r"C:\P\b.jpg"));
        assert!(a < 0 && b < 0 && a != b);
        assert_eq!(st.id_for(Path::new(r"c:/p/A.JPG")), a, "case and slashes do not matter");
    }

    #[test]
    fn listing_keeps_the_opened_file_and_its_id() {
        let mut st = OpenedState::default();
        let mut first = item(r"c:\p\b.jpg");
        first.id = st.id_for(&first.path);
        let id = first.id;
        st.file = Some(first);
        st.set_listing(vec![item(r"C:\P\a.jpg"), item(r"C:\P\B.JPG"), item(r"C:\P\c.jpg")]);
        let ids: Vec<_> = st.items.iter().map(|i| (i.path.to_string_lossy().into_owned(), i.id)).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[1], (r"C:\P\B.JPG".to_string(), id), "the listing's spelling, the same id");
        // A hidden file missing from the listing stays.
        st.set_listing(vec![item(r"C:\P\a.jpg")]);
        assert_eq!(st.items.len(), 2);
        st.remove(id);
        assert_eq!(st.items.len(), 1);
    }
}
