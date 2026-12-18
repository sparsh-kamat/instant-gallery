//! Recursive listing of media files.

use std::fs::{self, DirEntry, Metadata};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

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

/// Directory names that are never descended into (compared case-insensitively).
const SKIP_DIR_NAMES: &[&str] = &["$recycle.bin", "system volume information", "node_modules"];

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
///
/// Details:
/// * Paths are reported under the root exactly as given (roots are only
///   canonicalised to detect overlaps), so the same root always yields the
///   same path strings.
/// * The roots themselves are always walked, even if hidden; the hidden /
///   system / skip-list rules apply to everything below them.
/// * Hidden or system *files* and dot-files (e.g. macOS `._IMG_1234.JPG`
///   resource forks) are skipped too.
/// * "Not followed" means name-surrogate reparse points (symlinks, junctions,
///   mount points). Other reparse points such as OneDrive cloud placeholders
///   are ordinary files and folders and are listed.
/// * Paths that are not valid Unicode are skipped (the index stores UTF-8).
/// * Uses the current rayon pool (call it inside `ThreadPool::install` to
///   choose the pool).
pub fn scan_roots(roots: &[PathBuf]) -> Vec<FileEntry> {
    let roots = dedup_roots(roots);
    let sink: Mutex<Vec<FileEntry>> = Mutex::new(Vec::new());
    rayon::scope(|s| {
        for root in roots {
            let sink = &sink;
            s.spawn(move |s| walk_dir(s, root, sink));
        }
    });
    sink.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Drop roots that are missing, duplicated, or inside another root.
/// Returns the surviving roots as given (not canonicalised).
fn dedup_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut canon: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(roots.len());
    for root in roots {
        match fs::canonicalize(root) {
            Ok(c) if c.is_dir() => canon.push((c, root.clone())),
            Ok(_) => log::warn!("scan: root is not a folder: {}", root.display()),
            Err(e) => log::warn!("scan: skipping root {}: {e}", root.display()),
        }
    }
    // Shorter (outer) paths first, so a nested root is always checked against
    // its ancestors that were already kept.
    canon.sort_by(|a, b| {
        a.0.components()
            .count()
            .cmp(&b.0.components().count())
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut kept: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(canon.len());
    for (c, original) in canon {
        if kept.iter().any(|(k, _)| c.starts_with(k)) {
            log::debug!("scan: root {} is inside another root", original.display());
            continue;
        }
        kept.push((c, original));
    }
    kept.into_iter().map(|(_, original)| original).collect()
}

fn walk_dir<'s>(s: &rayon::Scope<'s>, dir: PathBuf, sink: &'s Mutex<Vec<FileEntry>>) {
    let read = match fs::read_dir(&dir) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("scan: cannot read {}: {e}", dir.display());
            return;
        }
    };
    let mut files = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                log::debug!("scan: bad entry in {}: {e}", dir.display());
                continue;
            }
        };
        visit_entry(s, entry, sink, &mut files);
    }
    if !files.is_empty() {
        sink.lock().unwrap_or_else(|e| e.into_inner()).append(&mut files);
    }
}

fn visit_entry<'s>(
    s: &rayon::Scope<'s>,
    entry: DirEntry,
    sink: &'s Mutex<Vec<FileEntry>>,
    files: &mut Vec<FileEntry>,
) {
    // On Windows, file_type() and metadata() come from the directory listing
    // itself: no extra system calls per file.
    let Ok(file_type) = entry.file_type() else { return };
    if file_type.is_symlink() {
        return;
    }
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
        log::debug!("scan: skipping non-Unicode name in {}", entry.path().display());
        return;
    };
    if name.starts_with('.') {
        return;
    }
    if file_type.is_dir() {
        if SKIP_DIR_NAMES.iter().any(|n| name.eq_ignore_ascii_case(n)) {
            return;
        }
        if let Ok(meta) = entry.metadata() {
            if is_hidden_or_system(&meta) {
                return;
            }
        }
        let path = entry.path();
        s.spawn(move |s| walk_dir(s, path, sink));
        return;
    }
    if !file_type.is_file() {
        return;
    }
    let path = entry.path();
    let Some(kind) = MediaKind::from_path(&path) else { return };
    let Ok(meta) = entry.metadata() else { return };
    if is_hidden_or_system(&meta) {
        return;
    }
    if path.to_str().is_none() {
        return;
    }
    files.push(entry_from(path, kind, &meta));
}

fn entry_from(path: PathBuf, kind: MediaKind, meta: &Metadata) -> FileEntry {
    let modified = meta.modified().map(unix_seconds).unwrap_or(0);
    // `created` is unsupported on some file systems; fall back to modified.
    let created = meta.created().map(unix_seconds).unwrap_or(modified);
    FileEntry { path, kind, size: meta.len(), modified, created }
}

/// List the photos and videos directly inside `dir` (not its subfolders),
/// with the same filtering as [`scan_roots`]: dot-files (macOS `._` resource
/// forks), hidden and system files and symlinks are skipped; cloud
/// placeholders are listed like any file (nothing is read, so nothing is
/// downloaded). Output order is unspecified; an unreadable folder gives an
/// empty list.
pub fn list_folder(dir: &Path) -> Vec<FileEntry> {
    let read = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("scan: cannot read {}: {e}", dir.display());
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for entry in read.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Some(kind) = MediaKind::from_path(&path) else { continue };
        let Ok(meta) = entry.metadata() else { continue };
        if is_hidden_or_system(&meta) {
            continue;
        }
        out.push(entry_from(path, kind, &meta));
    }
    out
}

/// The [`FileEntry`] of one file the user asked for by name, or `None` if it
/// is not an existing photo / video file. Unlike [`list_folder`] it does not
/// hide dot-files or hidden files: the user explicitly picked this one.
pub fn file_entry(path: &Path) -> Option<FileEntry> {
    let kind = MediaKind::from_path(path)?;
    let meta = fs::metadata(path).ok()?;
    meta.is_file().then(|| entry_from(path.to_path_buf(), kind, &meta))
}

#[cfg(windows)]
fn is_hidden_or_system(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
    meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_hidden_or_system(_meta: &Metadata) -> bool {
    false
}

/// Convert a `SystemTime` to Unix seconds (negative before 1970).
pub fn unix_seconds(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs().min(i64::MAX as u64) as i64,
        Err(e) => -(e.duration().as_secs().min(i64::MAX as u64) as i64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::Path;

    fn touch(p: &Path, bytes: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![0u8; bytes]).unwrap();
    }

    fn names(entries: &[FileEntry], root: &Path) -> HashSet<String> {
        entries
            .iter()
            .map(|e| {
                e.path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        touch(&r.join("a.jpg"), 10);
        touch(&r.join("b.MP4"), 20);
        touch(&r.join("notes.txt"), 5);
        touch(&r.join("noext"), 5);
        touch(&r.join("sub/c.png"), 30);
        touch(&r.join("sub/deeper/d.heic"), 40);
        touch(&r.join("sub/deeper/e.mov"), 50);
        touch(&r.join("sub/deeper/f.docx"), 50);
        touch(&r.join(".hidden/g.jpg"), 1);
        touch(&r.join("node_modules/h.png"), 1);
        touch(&r.join("$RECYCLE.BIN/i.jpg"), 1);
        touch(&r.join("System Volume Information/j.jpg"), 1);
        touch(&r.join("sub/._k.jpg"), 1);
        dir
    }

    #[test]
    fn list_folder_is_flat_and_filtered() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("a.jpg"), 3);
        touch(&root.join("B.MP4"), 3);
        touch(&root.join("notes.txt"), 3);
        touch(&root.join("._a.jpg"), 3);
        touch(&root.join("sub").join("deep.jpg"), 3);
        let got = names(&list_folder(root), root);
        assert_eq!(got, ["a.jpg", "B.MP4"].iter().map(|s| s.to_string()).collect());
        assert!(list_folder(&root.join("missing")).is_empty());
    }

    #[test]
    fn file_entry_checks_kind_and_existence() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("a.jpg"), 7);
        touch(&root.join("a.txt"), 7);
        touch(&root.join("._hidden.jpg"), 7);
        let e = file_entry(&root.join("a.jpg")).unwrap();
        assert_eq!((e.kind, e.size), (MediaKind::Photo, 7));
        assert!(file_entry(&root.join("a.txt")).is_none());
        assert!(file_entry(&root.join("nope.jpg")).is_none());
        assert!(file_entry(root).is_none());
        assert!(file_entry(&root.join("._hidden.jpg")).is_some());
    }

    #[test]
    fn scans_nested_media_only() {
        let dir = tree();
        let root = dir.path().to_path_buf();
        let found = scan_roots(std::slice::from_ref(&root));
        let expected: HashSet<String> = ["a.jpg", "b.MP4", "sub/c.png", "sub/deeper/d.heic", "sub/deeper/e.mov"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(names(&found, &root), expected);
        let b = found.iter().find(|e| e.path.ends_with("b.MP4")).unwrap();
        assert_eq!(b.kind, MediaKind::Video);
        assert_eq!(b.size, 20);
        let now = unix_seconds(SystemTime::now());
        assert!((now - b.modified).abs() < 600, "modified {} vs now {now}", b.modified);
        assert!((now - b.created).abs() < 600);
        let a = found.iter().find(|e| e.path.ends_with("a.jpg")).unwrap();
        assert_eq!(a.kind, MediaKind::Photo);
        // Paths are reported under the root as given.
        assert!(found.iter().all(|e| e.path.starts_with(&root)));
    }

    #[cfg(windows)]
    #[test]
    fn skips_hidden_attribute_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        touch(&r.join("visible/a.jpg"), 1);
        touch(&r.join("secret/b.jpg"), 1);
        let status = std::process::Command::new("attrib")
            .arg("+h")
            .arg(r.join("secret"))
            .status()
            .unwrap();
        assert!(status.success());
        let found = scan_roots(&[r.to_path_buf()]);
        assert_eq!(names(&found, r), HashSet::from(["visible/a.jpg".to_string()]));
    }

    #[test]
    fn overlapping_and_missing_roots() {
        let dir = tree();
        let root = dir.path().to_path_buf();
        let roots = vec![
            root.join("sub"),
            root.clone(),
            root.join("sub").join("deeper"),
            root.clone(),
            root.join("does-not-exist"),
            root.join("a.jpg"), // a file, not a folder
        ];
        let found = scan_roots(&roots);
        assert_eq!(found.len(), 5, "{found:#?}");
        let unique: HashSet<_> = found.iter().map(|e| e.path.clone()).collect();
        assert_eq!(unique.len(), 5);
    }

    #[test]
    fn sibling_roots_with_common_prefix_are_both_scanned() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        touch(&r.join("Pics/a.jpg"), 1);
        touch(&r.join("Pics2/b.jpg"), 1);
        let found = scan_roots(&[r.join("Pics"), r.join("Pics2")]);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn empty_roots() {
        assert!(scan_roots(&[]).is_empty());
    }

    #[test]
    fn unix_seconds_handles_pre_epoch() {
        use std::time::Duration;
        assert_eq!(unix_seconds(UNIX_EPOCH + Duration::from_secs(5)), 5);
        assert_eq!(unix_seconds(UNIX_EPOCH - Duration::from_secs(5)), -5);
    }
}
