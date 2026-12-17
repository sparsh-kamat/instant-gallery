//! Background library: cache first, then scan, diff and update.

use std::path::PathBuf;
use std::sync::Arc;

use crate::{MediaItem, MetadataProvider};

/// Events sent from the library thread. The callback runs on the library
/// thread; the UI must marshal to its own thread (e.g. `slint::invoke_from_event_loop`).
#[derive(Debug, Clone)]
pub enum LibraryEvent {
    /// The complete current list of items (order unspecified). Sent once as
    /// soon as the cache is loaded (possibly empty), then again after any scan
    /// that changed something.
    Items(Arc<Vec<MediaItem>>),
    /// Metadata reading progress for new or changed files.
    Progress { done: usize, total: usize },
    /// A scan pass is complete (sent even if nothing changed).
    ScanFinished,
    /// Non-fatal problem worth showing to the user.
    Error(String),
}

pub struct LibraryConfig {
    /// SQLite file, e.g. %LOCALAPPDATA%\Reel\library.db.
    pub db_path: PathBuf,
    /// Folders to scan. If the index has a saved `roots` setting, the app
    /// decides which to use; the library just scans what it is given.
    pub roots: Vec<PathBuf>,
}

/// Handle to the running library thread. Dropping it stops the thread.
pub struct LibraryHandle {
    _private: (),
}

/// Start the library thread.
///
/// Pipeline: open index -> `Items(cached)` -> `scan_roots` -> diff by
/// (path, size, modified) -> read metadata for new/changed files in parallel
/// via `provider` (sending `Progress` at most ~10x per second) -> upsert ->
/// remove missing -> `Items(updated)` if anything changed -> `ScanFinished`.
pub fn start(
    config: LibraryConfig,
    provider: Arc<dyn MetadataProvider>,
    on_event: impl Fn(LibraryEvent) + Send + 'static,
) -> LibraryHandle {
    let _ = (config, provider, on_event);
    todo!("reel-core: library::start")
}

impl LibraryHandle {
    /// Queue another scan pass (coalesced if one is already queued).
    pub fn rescan(&self) {
        todo!("reel-core: LibraryHandle::rescan")
    }

    /// Replace the scanned folders, persist them as the `roots` setting, and rescan.
    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        let _ = roots;
        todo!("reel-core: LibraryHandle::set_roots")
    }

    /// Forget a file the app just deleted, then send `Items`.
    pub fn forget(&self, path: PathBuf) {
        let _ = path;
        todo!("reel-core: LibraryHandle::forget")
    }

    /// Read a setting from the index (blocking round trip to the library thread).
    pub fn get_setting(&self, key: &str) -> Option<String> {
        let _ = key;
        todo!("reel-core: LibraryHandle::get_setting")
    }

    /// Write a setting (fire and forget).
    pub fn set_setting(&self, key: &str, value: &str) {
        let _ = (key, value);
        todo!("reel-core: LibraryHandle::set_setting")
    }
}
