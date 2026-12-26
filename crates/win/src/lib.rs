//! Windows integration for Instant Gallery.
//!
//! Everything that touches COM / Win32 lives here so `gallery-core` stays portable.
//! Every public function initialises COM on the calling thread if needed
//! (thread-local guard, single-threaded apartment unless the thread is already
//! MTA; uninitialised again when the thread exits), so callers never have to.
//!
//! Threading notes:
//! * All functions are safe to call from any thread, including rayon workers.
//!   COM objects never cross threads; each thread gets its own WIC factory.
//! * `pick_folder`, `open_with_default` and `reveal_in_explorer` show UI and
//!   should be called from the UI thread (or a thread that pumps messages).
//! * [`VideoPlayer`] runs each video on its own thread (multithreaded COM
//!   apartment); its methods only post commands and never block, and its
//!   callbacks run on that thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use gallery_core::{MediaKind, Metadata, MetadataProvider};

mod com;
mod openwith;
mod player;
mod power;
mod props;
mod service;
mod shell;
mod style;
mod thumb;
mod wic;
mod wallpaper;
mod window;

pub use com::{filetime_to_unix, is_cloud_placeholder};
pub use openwith::{
    is_packaged, open_default_apps_settings, open_with_registered, register_open_with, unregister_open_with,
};
pub use player::{PlayerEvent, VideoPlayer};
#[doc(hidden)]
pub use props::{read_metadata_with, StoreMode};
#[doc(hidden)]
pub use thumb::shell_thumbnail_raw;
pub use thumb::{bgra_to_rgba, fit_within};
pub use window::ScreenRect;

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
///
/// Uses `SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK` (a larger cached thumbnail
/// is accepted and shrunk here with an area filter), so the result is never a
/// generic file-type icon. If the shell has no thumbnail:
/// * cloud-only placeholders ([`is_cloud_placeholder`]) return `Err` right away,
///   so browsing never makes OneDrive / iCloud download files;
/// * otherwise the extension's registered thumbnail handler is run directly
///   (needed for local files inside sync roots such as iCloud Photos, where the
///   shell refuses with `WTS_E_NOSTORAGEPROVIDERTHUMBNAILHANDLER`);
/// * then photos fall back to a WIC decode ([`decode_image`]) at `size` x `size`;
/// * anything still failing returns `Err`, and the UI should draw its own
///   placeholder (e.g. a film icon) for that tile.
pub fn shell_thumbnail(path: &Path, size: u32) -> Result<Rgba> {
    thumb::shell_thumbnail(path, size)
}

/// Full-quality decode for the viewer via WIC, scaled down (never up) to fit
/// `max_w` x `max_h`, with EXIF orientation applied. Supports every format
/// Windows has a WIC codec for (JPEG, PNG, HEIC with the extension, RAW...).
/// A limit of 0 means "no limit" on that axis.
///
/// This reads the whole file: for a cloud-only placeholder the sync provider
/// downloads it first (like opening it in Photos). Call it for files the user
/// opens, not for background work; check [`is_cloud_placeholder`] to show a
/// "downloading" state.
pub fn decode_image(path: &Path, max_w: u32, max_h: u32) -> Result<Rgba> {
    wic::decode_image(path, max_w, max_h)
}

/// EXIF orientation (1..=8) of an image as WIC reads it, or `None`.
/// Opens the file with WIC, so the same cloud caveat as [`decode_image`] applies.
pub fn exif_orientation(path: &Path) -> Option<u16> {
    wic::exif_orientation(path)
}

/// Metadata from the Windows property system (`IShellItem2` / `IPropertyStore`):
/// date taken / media created, pixel dimensions, video duration.
/// Missing properties become `None`; never panics.
///
/// Width / height are as displayed: Windows already applies EXIF orientation
/// to photo dimensions, and video frame sizes are swapped here for 90 / 270
/// degree rotations (portrait phone videos). Cloud-only placeholders are not
/// downloaded (their content properties are just `None`).
pub struct ShellMetadata;

impl MetadataProvider for ShellMetadata {
    fn read(&self, path: &Path, kind: MediaKind) -> Metadata {
        props::read_metadata_with(path, kind, StoreMode::DEFAULT)
    }
}

/// The user's Pictures and Videos known folders (that exist), deduplicated.
/// A folder nested inside another returned folder is dropped too.
pub fn default_media_folders() -> Vec<PathBuf> {
    shell::default_media_folders()
}

/// Open with the default app (e.g. videos in Media Player).
pub fn open_with_default(path: &Path) -> Result<()> {
    shell::open_with_default(path)
}

/// Set `path` as the desktop wallpaper on every monitor (`IDesktopWallpaper`).
/// Only reads the file; never modifies it.
pub fn set_desktop_wallpaper(path: &Path) -> Result<()> {
    wallpaper::set_desktop_wallpaper(path)
}

/// Set `path` as the lock screen image (`Windows.System.UserProfile.LockScreen`).
/// Blocking, but safe to call from any thread. Only reads the file.
pub fn set_lock_screen(path: &Path) -> Result<()> {
    wallpaper::set_lock_screen(path)
}

/// Keep the display (and so the PC) awake while `on`, for example during a
/// slideshow; `false` gives the normal power rules back. The setting belongs
/// to the calling thread, so call both from the same thread (the UI thread).
pub fn keep_display_awake(on: bool) {
    power::keep_display_awake(on)
}

/// Open File Explorer with the file selected.
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    shell::reveal_in_explorer(path)
}

/// Move to the Recycle Bin (undoable), without a confirmation dialog.
/// If the file cannot be recycled (e.g. on a network share) Windows asks the
/// user before deleting it permanently, rather than deleting it silently.
pub fn move_to_recycle_bin(path: &Path) -> Result<()> {
    shell::move_to_recycle_bin(path)
}

/// Ask the user for a folder with the standard Windows folder picker.
/// `owner` is the parent window handle (HWND as isize), or 0.
pub fn pick_folder(owner: isize) -> Option<PathBuf> {
    shell::pick_folder(owner)
}

/// Give a top-level window the Windows 11 Mica backdrop and dark/light title
/// bar to match. No-op (Ok) on Windows 10.
///
/// Mica only shows through where the window's client area is not painted
/// opaque by the renderer.
pub fn apply_window_style(hwnd: isize, dark: bool) -> Result<()> {
    style::apply_window_style(hwnd, dark)
}

/// Work area (monitor minus taskbar) of the monitor `hwnd` is on, or of the
/// primary monitor when `hwnd` is 0.
pub fn work_area_of_window(hwnd: isize) -> Option<ScreenRect> {
    window::work_area_of_window(hwnd)
}

/// Work areas of all connected monitors.
pub fn work_areas() -> Vec<ScreenRect> {
    window::work_areas()
}

/// Restore (if minimised) and raise a top-level window.
pub fn bring_to_front(hwnd: isize) {
    window::bring_to_front(hwnd)
}

/// Dark or light title bar without the Mica backdrop.
pub fn set_dark_title_bar(hwnd: isize, dark: bool) {
    window::set_dark_title_bar(hwnd, dark)
}

/// Whether Windows apps are set to dark mode.
pub fn system_prefers_dark() -> bool {
    style::system_prefers_dark()
}

/// Background thumbnail loader.
///
/// * Worker pool (default `min(8, cores / 2)`, at least 2), each with COM initialised.
/// * LIFO: the most recent request is served first, so whatever the user just
///   scrolled to loads first.
/// * A key already pending is not queued twice.
/// * `on_ready` runs on a worker thread.
/// * Dropping the service discards queued work and joins the workers (after
///   any in-flight thumbnail finishes).
pub struct ThumbnailService {
    pool: service::Pool,
}

impl ThumbnailService {
    pub fn new(size: u32, on_ready: impl Fn(u64, Result<Rgba>) + Send + Sync + 'static) -> Self {
        Self::with_workers(size, service::default_workers(), on_ready)
    }

    /// Like [`ThumbnailService::new`] with an explicit worker count (min 1).
    pub fn with_workers(
        size: u32,
        workers: usize,
        on_ready: impl Fn(u64, Result<Rgba>) + Send + Sync + 'static,
    ) -> Self {
        ThumbnailService {
            pool: service::Pool::new(size, workers, Arc::new(shell_thumbnail), Arc::new(on_ready)),
        }
    }

    pub fn request(&self, key: u64, path: PathBuf) {
        self.pool.request(key, path)
    }

    /// Drop everything still queued (e.g. after a big scroll jump or a sort change).
    pub fn clear_pending(&self) {
        self.pool.clear_pending()
    }

    /// Change the longest edge for thumbnails loaded from now on (already
    /// running jobs finish at the old size).
    pub fn set_size(&self, size: u32) {
        self.pool.set_size(size)
    }

    pub fn size(&self) -> u32 {
        self.pool.size()
    }

    /// Number of requests waiting for a worker.
    pub fn queued(&self) -> usize {
        self.pool.queued()
    }
}
