//! Platform-independent core of Instant Gallery.
//!
//! * [`scan`]: fast recursive listing of media files under a set of root folders.
//! * [`folders`]: folder tree (with recursive counts) for the sidebar.
//! * [`index`]: SQLite cache of everything we know about each file.
//! * [`library`]: background orchestration (cache -> scan -> diff -> metadata -> events).
//! * [`opened`]: opening one file from the command line and listing its folder.
//! * [`timeline`]: month grouping and row layout for the virtualised grid.
//!
//! Nothing in this crate calls Windows APIs; platform metadata comes in through
//! the [`MetadataProvider`] trait so everything here is unit-testable.

pub mod folders;
pub mod index;
pub mod library;
pub mod opened;
pub mod scan;
pub mod timeline;

use std::path::{Path, PathBuf};

/// File extensions (lower case, no dot) treated as photos.
pub const PHOTO_EXTS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "gif", "bmp", "webp", "heic", "heif", "avif", "tif", "tiff",
    "jxr", "jxl", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf",
];

/// File extensions (lower case, no dot) treated as videos.
pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mov", "avi", "wmv", "mkv", "webm", "3gp", "mts", "m2ts", "mpg", "mpeg",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Photo,
    Video,
}

impl MediaKind {
    /// Classify a file by its extension (case-insensitive). `None` means "not media".
    pub fn from_path(path: &Path) -> Option<MediaKind> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if PHOTO_EXTS.contains(&ext.as_str()) {
            Some(MediaKind::Photo)
        } else if VIDEO_EXTS.contains(&ext.as_str()) {
            Some(MediaKind::Video)
        } else {
            None
        }
    }
}

/// Facts read from inside the file (EXIF / container), supplied by a [`MetadataProvider`].
/// All timestamps in this crate are Unix seconds, UTC.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Metadata {
    /// Date taken (photos) or media created (videos).
    pub taken: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Videos only.
    pub duration_ms: Option<u64>,
}

/// One photo or video in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItem {
    /// Stable SQLite row id. Also used as the thumbnail cache key.
    pub id: i64,
    pub path: PathBuf,
    pub kind: MediaKind,
    pub size: u64,
    /// File system modified time.
    pub modified: i64,
    /// File system created time.
    pub created: i64,
    /// Marked as a favorite (the heart). Kept across rescans.
    pub favorite: bool,
    pub meta: Metadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortKey {
    /// Date taken, falling back to the earlier of created / modified.
    #[default]
    Taken,
    /// File modified time (asked for by users of the old Photos app).
    Modified,
    /// File name, case-insensitive, A to Z. Not a timeline sort: sections are
    /// grouped by the first letter of the file name instead of by month.
    Name,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Photos,
    Videos,
}

impl Filter {
    pub fn accepts(self, kind: MediaKind) -> bool {
        match self {
            Filter::All => true,
            Filter::Photos => kind == MediaKind::Photo,
            Filter::Videos => kind == MediaKind::Video,
        }
    }
}

impl MediaItem {
    /// The timestamp used to place this item on the timeline. `SortKey::Name`
    /// has no timestamp; it falls back to the "taken" rule so date-based views
    /// ("On this day", the viewer subtitle) stay meaningful.
    pub fn sort_time(&self, key: SortKey) -> i64 {
        match key {
            SortKey::Taken | SortKey::Name => self.meta.taken.unwrap_or(self.created.min(self.modified)),
            SortKey::Modified => self.modified,
        }
    }
}

/// Reads [`Metadata`] from a file. Implemented by `gallery-win` with the Windows
/// property system. Must be callable from any thread (it is used from rayon).
pub trait MetadataProvider: Send + Sync {
    fn read(&self, path: &Path, kind: MediaKind) -> Metadata;
}

/// A provider that reads nothing. Useful for tests and as a fallback.
pub struct NoMetadata;

impl MetadataProvider for NoMetadata {
    fn read(&self, _path: &Path, _kind: MediaKind) -> Metadata {
        Metadata::default()
    }
}

/// Convenience used by several modules.
pub fn to_path_buf(p: impl AsRef<Path>) -> PathBuf {
    p.as_ref().to_path_buf()
}
