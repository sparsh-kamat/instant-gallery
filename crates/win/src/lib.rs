//! Windows integration for Reel.
//!
//! Everything that touches COM / Win32 lives here so `reel-core` stays portable.
//! Every public function initialises COM on the calling thread if needed
//! (thread-local guard), so callers never have to.

use std::path::{Path, PathBuf};

use anyhow::Result;
use reel_core::{MediaKind, Metadata, MetadataProvider};

/// A decoded bitmap: straight (non-premultiplied) RGBA8, row-major, no padding.
#[derive(Debug, Clone)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Thumbnail of a photo or video from the Windows shell, using the same
/// thumbnail cache as File Explorer (`IShellItemImageFactory`).
/// `size` is the longest edge in pixels; aspect ratio is preserved.
/// Videos get a real frame (not a generic icon) whenever Windows has a codec.
pub fn shell_thumbnail(path: &Path, size: u32) -> Result<Rgba> {
    let _ = (path, size);
    todo!("reel-win: shell_thumbnail")
}

/// Full-quality decode for the viewer via WIC, scaled down (never up) to fit
/// `max_w` x `max_h`, with EXIF orientation applied. Supports every format
/// Windows has a WIC codec for (JPEG, PNG, HEIC with the extension, RAW...).
pub fn decode_image(path: &Path, max_w: u32, max_h: u32) -> Result<Rgba> {
    let _ = (path, max_w, max_h);
    todo!("reel-win: decode_image")
}

/// Metadata from the Windows property system (`IShellItem2` / `IPropertyStore`):
/// date taken / media created, pixel dimensions, video duration.
/// Missing properties become `None`; never panics.
pub struct ShellMetadata;

impl MetadataProvider for ShellMetadata {
    fn read(&self, path: &Path, kind: MediaKind) -> Metadata {
        let _ = (path, kind);
        todo!("reel-win: ShellMetadata::read")
    }
}

/// The user's Pictures and Videos known folders (that exist), deduplicated.
pub fn default_media_folders() -> Vec<PathBuf> {
    todo!("reel-win: default_media_folders")
}

/// Open with the default app (e.g. videos in Media Player).
pub fn open_with_default(path: &Path) -> Result<()> {
    let _ = path;
    todo!("reel-win: open_with_default")
}

/// Open File Explorer with the file selected.
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    let _ = path;
    todo!("reel-win: reveal_in_explorer")
}

/// Move to the Recycle Bin (undoable), without a confirmation dialog.
pub fn move_to_recycle_bin(path: &Path) -> Result<()> {
    let _ = path;
    todo!("reel-win: move_to_recycle_bin")
}

/// Ask the user for a folder with the standard Windows folder picker.
/// `owner` is the parent window handle (HWND as isize), or 0.
pub fn pick_folder(owner: isize) -> Option<PathBuf> {
    let _ = owner;
    todo!("reel-win: pick_folder")
}

/// Give a top-level window the Windows 11 Mica backdrop and dark/light title
/// bar to match. No-op (Ok) on Windows 10.
pub fn apply_window_style(hwnd: isize, dark: bool) -> Result<()> {
    let _ = (hwnd, dark);
    todo!("reel-win: apply_window_style")
}

/// Whether Windows apps are set to dark mode.
pub fn system_prefers_dark() -> bool {
    todo!("reel-win: system_prefers_dark")
}

/// Background thumbnail loader.
///
/// * Worker pool (default `min(8, cores / 2)`, at least 2), each with COM initialised.
/// * LIFO: the most recent request is served first, so whatever the user just
///   scrolled to loads first.
/// * A key already pending is not queued twice.
/// * `on_ready` runs on a worker thread.
pub struct ThumbnailService {
    _private: (),
}

impl ThumbnailService {
    pub fn new(size: u32, on_ready: impl Fn(u64, Result<Rgba>) + Send + Sync + 'static) -> Self {
        let _ = (size, on_ready);
        todo!("reel-win: ThumbnailService::new")
    }

    pub fn request(&self, key: u64, path: PathBuf) {
        let _ = (key, path);
        todo!("reel-win: ThumbnailService::request")
    }

    /// Drop everything still queued (e.g. after a big scroll jump or a sort change).
    pub fn clear_pending(&self) {
        todo!("reel-win: ThumbnailService::clear_pending")
    }
}
