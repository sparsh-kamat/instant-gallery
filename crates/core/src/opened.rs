//! Opening a single file (File Explorer "Open with"): the file itself, then
//! the other photos and videos in its folder. None of this touches the index.

use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::scan::{self, FileEntry};
use crate::{MediaItem, MetadataProvider};

/// Result of looking at the command line.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LaunchTarget {
    /// The photo or video to open straight in the viewer.
    pub file: Option<PathBuf>,
    /// A path argument that could not be opened (missing, or not media).
    pub rejected: Option<PathBuf>,
}

/// Pick the file to open from the arguments (without the program name).
/// Flags (`--x`) are skipped; the first other argument that exists and has a
/// photo / video extension wins. If there is a path argument but none
/// qualifies, the first one is reported in `rejected`.
pub fn launch_target(args: &[String], exists: impl Fn(&Path) -> bool) -> LaunchTarget {
    let mut first_bad = None;
    for arg in args.iter().filter(|a| !a.starts_with("--") && !a.is_empty()) {
        let path = PathBuf::from(arg);
        if crate::MediaKind::from_path(&path).is_some() && exists(&path) {
            return LaunchTarget { file: Some(path), rejected: None };
        }
        first_bad.get_or_insert(path);
    }
    LaunchTarget { file: None, rejected: first_bad }
}

fn to_item(entry: FileEntry, provider: &dyn MetadataProvider) -> MediaItem {
    let meta = provider.read(&entry.path, entry.kind);
    MediaItem {
        id: 0,
        path: entry.path,
        kind: entry.kind,
        size: entry.size,
        modified: entry.modified,
        created: entry.created,
        favorite: false,
        meta,
    }
}

/// The item for one file. `id` is left at 0 for the caller to assign.
pub fn item_for_file(path: &Path, provider: &dyn MetadataProvider) -> Option<MediaItem> {
    scan::file_entry(path).map(|e| to_item(e, provider))
}

/// Every photo and video directly in `dir`, metadata read in parallel.
/// `id`s are 0 (assigned by the caller). Order is unspecified.
pub fn load_folder(dir: &Path, provider: &dyn MetadataProvider) -> Vec<MediaItem> {
    scan::list_folder(dir).into_par_iter().map(|e| to_item(e, provider)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MediaKind, NoMetadata};

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn picks_first_existing_media_file() {
        let exists = |p: &Path| p.to_string_lossy() != r"C:\gone.jpg";
        let t = launch_target(&args(&["--dark", r"C:\a\b.JPG", r"C:\c.png"]), exists);
        assert_eq!(t, LaunchTarget { file: Some(PathBuf::from(r"C:\a\b.JPG")), rejected: None });
        // Skips a missing one for a later good one.
        let t = launch_target(&args(&[r"C:\gone.jpg", r"C:\c.mp4"]), exists);
        assert_eq!(t.file, Some(PathBuf::from(r"C:\c.mp4")));
        assert_eq!(t.rejected, None);
    }

    #[test]
    fn reports_rejected_paths() {
        let t = launch_target(&args(&["--mock", r"C:\notes.txt"]), |_| true);
        assert_eq!(t, LaunchTarget { file: None, rejected: Some(PathBuf::from(r"C:\notes.txt")) });
        let t = launch_target(&args(&[r"C:\gone.jpg"]), |_| false);
        assert_eq!(t.rejected, Some(PathBuf::from(r"C:\gone.jpg")));
        assert_eq!(launch_target(&args(&["--light"]), |_| true), LaunchTarget::default());
        assert_eq!(launch_target(&[], |_| true), LaunchTarget::default());
    }

    #[test]
    fn loads_one_folder_flat() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["a.jpg", "b.mp4", "c.txt", "._a.jpg", "sub/d.jpg"] {
            let p = dir.path().join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
        }
        let mut items = load_folder(dir.path(), &NoMetadata);
        items.sort_by(|a, b| a.path.cmp(&b.path));
        let names: Vec<_> = items.iter().map(|i| i.path.file_name().unwrap().to_str().unwrap()).collect();
        assert_eq!(names, ["a.jpg", "b.mp4"]);
        assert_eq!(items[1].kind, MediaKind::Video);
        let one = item_for_file(&dir.path().join("a.jpg"), &NoMetadata).unwrap();
        assert_eq!((one.id, one.size), (0, 1));
        assert!(item_for_file(&dir.path().join("c.txt"), &NoMetadata).is_none());
    }
}
