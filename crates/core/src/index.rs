//! SQLite cache of the library, so the second launch shows the grid instantly.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::scan::FileEntry;
use crate::{MediaItem, Metadata};

/// The on-disk index. Not `Sync`; owned by the library thread.
pub struct Index {
    _private: (),
}

impl Index {
    /// Open (creating if needed) the index at `path`. Runs schema migrations,
    /// enables WAL. A corrupt database is deleted and recreated, never fatal.
    pub fn open(path: &Path) -> Result<Index> {
        let _ = path;
        todo!("reel-core: Index::open")
    }

    pub fn open_in_memory() -> Result<Index> {
        todo!("reel-core: Index::open_in_memory")
    }

    /// Every item in the index. Must be fast: 50k rows in well under 100 ms.
    pub fn load_all(&self) -> Result<Vec<MediaItem>> {
        todo!("reel-core: Index::load_all")
    }

    /// Insert or update by path, in one transaction. Returns the stored items
    /// (with ids; an existing path keeps its id).
    pub fn upsert(&mut self, entries: &[(FileEntry, Metadata)]) -> Result<Vec<MediaItem>> {
        let _ = entries;
        todo!("reel-core: Index::upsert")
    }

    /// Delete these paths, in one transaction. Unknown paths are ignored.
    pub fn remove_paths(&mut self, paths: &[PathBuf]) -> Result<()> {
        let _ = paths;
        todo!("reel-core: Index::remove_paths")
    }

    /// Small key/value store for app settings (roots, sort key, tile size...).
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let _ = key;
        todo!("reel-core: Index::get_setting")
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<()> {
        let _ = (key, value);
        todo!("reel-core: Index::set_setting")
    }
}
