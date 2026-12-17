//! Recursive listing of media files.

use std::path::PathBuf;

use crate::MediaKind;

/// A media file found on disk, before metadata is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub size: u64,
    /// Unix seconds.
    pub modified: i64,
    /// Unix seconds.
    pub created: i64,
}

/// List every photo and video under `roots`, recursively.
///
/// Contract:
/// * Roots that are missing or unreadable are skipped (logged, not an error).
/// * Overlapping roots (one inside another) produce each file once.
/// * Symlinks / junctions are not followed. Hidden and system directories
///   (dot-folders, `$RECYCLE.BIN`, `System Volume Information`, `node_modules`)
///   are skipped.
/// * Fast: walks roots in parallel; ~13k files should take well under 1 s warm.
/// * Output order is unspecified.
pub fn scan_roots(roots: &[PathBuf]) -> Vec<FileEntry> {
    let _ = roots;
    todo!("reel-core: scan_roots")
}
