//! The data source behind the UI: the real library (gallery-core + gallery-win) or
//! the mock one. Everything the UI needs goes through [`Backend`] (owned by the
//! UI thread) or [`Platform`] (a `Copy` token usable from worker threads).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use gallery_core::library::{LibraryConfig, LibraryEvent, LibraryHandle};
use gallery_core::timeline::{Row, Section};
use gallery_core::{Filter, MediaItem, MetadataProvider, NoMetadata, SortKey};
use gallery_win::{PlayerEvent, Rgba, ThumbnailService, VideoPlayer};

use crate::mock::{self, MockLibrary, MockThumbs};
use crate::mock_player::{MockPlayer, MockVideo};

/// Receives library events on a background thread.
pub type EventSink = Arc<dyn Fn(LibraryEvent) + Send + Sync>;
/// Receives finished thumbnails on a worker thread.
pub type ThumbSink = Arc<dyn Fn(u64, Result<Rgba>) + Send + Sync>;

/// Setting keys the app persists.
pub mod keys {
    pub const SORT: &str = "sort";
    pub const TILE_SIZE: &str = "tile_size";
    pub const NAV_COLLAPSED: &str = "nav_collapsed";
    /// Written by `LibraryHandle::set_roots` (newline-separated paths).
    pub const ROOTS: &str = "roots";
    /// Video playback: volume 0..1, mute and loop.
    pub const VOLUME: &str = "volume";
    pub const MUTED: &str = "muted";
    pub const LOOP: &str = "loop";
    pub const SHUFFLE: &str = "shuffle";
    /// The day (YYYY-MM-DD) the user hid the "On this day" banner.
    pub const OTD_DISMISSED: &str = "otd_dismissed";
    /// Slideshow: seconds per photo, and whether the order is shuffled.
    pub const SLIDE_INTERVAL: &str = "slideshow_interval";
    pub const SLIDE_SHUFFLE: &str = "slideshow_shuffle";
    /// The viewer window: "x,y,width,height,maximized" in physical pixels.
    pub const VIEWER_WINDOW: &str = "viewer_window";
    /// Gallery layout: "grid" (square tiles) or "mosaic" (aspect-ratio rows).
    pub const VIEW_MODE: &str = "view_mode";
    /// Video activation: "internal" (play in the app) or "external"
    /// (the system's default video player).
    pub const VIDEO_LAUNCH: &str = "video_launch";
    /// The viewer's mouse wheel: "navigate" (previous / next item) or "zoom".
    pub const WHEEL_ACTION: &str = "wheel_action";
}

/// What the app knows before the first event arrives.
pub struct Startup {
    pub settings: HashMap<String, String>,
    pub roots: Vec<PathBuf>,
    /// The library was started without a scan (the app opened a single file);
    /// the app asks for one the first time a library view is shown.
    pub scan_deferred: bool,
}

pub enum Backend {
    Real { library: LibraryHandle, thumbs: ThumbnailService },
    Mock { library: MockLibrary, thumbs: MockThumbs },
}

impl Backend {
    /// Open the real library at `db_path`. Settings (including the saved
    /// folders) are read from the index *before* the library thread starts, so
    /// the first scan already uses the user's folders.
    pub fn real(db_path: PathBuf, scan_on_start: bool, thumb_size: u32, events: EventSink, on_thumb: ThumbSink) -> (Backend, Startup) {
        if let Some(dir) = db_path.parent() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                log::warn!("could not create {}: {e}", dir.display());
            }
        }
        let mut settings = HashMap::new();
        match gallery_core::index::Index::open(&db_path) {
            Ok(index) => {
                for key in
                    [keys::SORT, keys::TILE_SIZE, keys::NAV_COLLAPSED, keys::ROOTS, keys::VOLUME, keys::MUTED, keys::LOOP, keys::SHUFFLE, keys::OTD_DISMISSED, keys::SLIDE_INTERVAL, keys::SLIDE_SHUFFLE, keys::VIEWER_WINDOW, keys::VIEW_MODE, keys::VIDEO_LAUNCH, keys::WHEEL_ACTION]
                {
                    match index.get_setting(key) {
                        Ok(Some(v)) => {
                            settings.insert(key.to_string(), v);
                        }
                        Ok(None) => {}
                        Err(e) => log::warn!("reading setting {key}: {e}"),
                    }
                }
            }
            Err(e) => log::warn!("could not open index to read settings: {e:#}"),
        }
        let mut roots = settings.get(keys::ROOTS).map(|s| parse_roots(s)).unwrap_or_default();
        if roots.is_empty() {
            roots = gallery_win::default_media_folders();
        }
        let config = LibraryConfig { db_path, roots: roots.clone(), scan_on_start };
        let library = gallery_core::library::start(config, Arc::new(gallery_win::ShellMetadata), move |ev| events(ev));
        let thumbs = ThumbnailService::new(thumb_size, move |key, result| on_thumb(key, result));
        (Backend::Real { library, thumbs }, Startup { settings, roots, scan_deferred: !scan_on_start })
    }

    pub fn mock(count: usize, scan_on_start: bool, thumb_size: u32, events: EventSink, on_thumb: ThumbSink) -> (Backend, Startup) {
        let library = MockLibrary::start(count, scan_on_start, events);
        let thumbs = MockThumbs::new(thumb_size, on_thumb);
        (Backend::Mock { library, thumbs }, Startup { settings: HashMap::new(), roots: mock::mock_roots(), scan_deferred: !scan_on_start })
    }

    pub fn platform(&self) -> Platform {
        match self {
            Backend::Real { .. } => Platform::Real,
            Backend::Mock { .. } => Platform::Mock,
        }
    }

    pub fn rescan(&self) {
        match self {
            Backend::Real { library, .. } => library.rescan(),
            Backend::Mock { library, .. } => library.rescan(),
        }
    }

    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        match self {
            Backend::Real { library, .. } => library.set_roots(roots),
            Backend::Mock { library, .. } => library.set_roots(roots),
        }
    }

    pub fn forget(&self, path: PathBuf) {
        match self {
            Backend::Real { library, .. } => library.forget(path),
            Backend::Mock { library, .. } => library.forget(path),
        }
    }

    pub fn set_favorite(&self, path: PathBuf, favorite: bool) {
        match self {
            Backend::Real { library, .. } => library.set_favorite(path, favorite),
            Backend::Mock { library, .. } => library.set_favorite(path, favorite),
        }
    }

    #[allow(dead_code)] // settings are read up front; kept for completeness
    pub fn get_setting(&self, key: &str) -> Option<String> {
        match self {
            Backend::Real { library, .. } => library.get_setting(key),
            Backend::Mock { library, .. } => library.get_setting(key),
        }
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        match self {
            Backend::Real { library, .. } => library.set_setting(key, value),
            Backend::Mock { library, .. } => library.set_setting(key, value),
        }
    }

    /// Queue a thumbnail; the result arrives through the `ThumbSink`.
    pub fn request_thumbnail(&self, id: i64, path: &Path) {
        match self {
            Backend::Real { thumbs, .. } => thumbs.request(id as u64, path.to_path_buf()),
            Backend::Mock { thumbs, .. } => thumbs.request(id as u64),
        }
    }

    pub fn set_thumbnail_size(&self, size: u32) {
        match self {
            Backend::Real { thumbs, .. } => thumbs.set_size(size),
            Backend::Mock { thumbs, .. } => thumbs.set_size(size),
        }
    }

    pub fn thumbnail_size(&self) -> u32 {
        match self {
            Backend::Real { thumbs, .. } => thumbs.size(),
            Backend::Mock { thumbs, .. } => thumbs.size(),
        }
    }

    pub fn clear_pending_thumbnails(&self) {
        match self {
            Backend::Real { thumbs, .. } => thumbs.clear_pending(),
            Backend::Mock { thumbs, .. } => thumbs.clear_pending(),
        }
    }

    pub fn group_by_month(&self, items: &[MediaItem], key: SortKey, filter: Filter) -> Vec<Section> {
        if key == SortKey::Name {
            // The name sort is a pure computation, shared by both backends.
            return gallery_core::timeline::group_by_name(items, filter);
        }
        match self {
            Backend::Real { .. } => gallery_core::timeline::group_by_month(items, key, filter),
            Backend::Mock { .. } => mock::group_by_month(items, key, filter),
        }
    }

    pub fn layout_rows(&self, sections: &[Section], columns: usize) -> Vec<Row> {
        match self {
            Backend::Real { .. } => gallery_core::timeline::layout_rows(sections, columns),
            Backend::Mock { .. } => mock::layout_rows(sections, columns),
        }
    }
}

/// Blocking platform operations, safe to call from any thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Real,
    Mock,
}

impl Platform {
    /// Full-quality image for the viewer, fitted to `max_w` x `max_h`.
    pub fn decode(self, id: i64, path: &Path, max_w: u32, max_h: u32) -> Result<Rgba> {
        match self {
            Platform::Real => gallery_win::decode_image(path, max_w, max_h),
            Platform::Mock => mock::decode(id, max_w, max_h),
        }
    }

    /// A large frame of a video for the viewer.
    pub fn video_frame(self, id: i64, path: &Path, size: u32) -> Result<Rgba> {
        match self {
            Platform::Real => gallery_win::shell_thumbnail(path, size),
            Platform::Mock => mock::decode(id, size, size),
        }
    }

    /// Keep the screen on while a slideshow runs (UI thread only).
    pub fn keep_awake(self, on: bool) {
        match self {
            Platform::Real => gallery_win::keep_display_awake(on),
            Platform::Mock => log::debug!("mock: keep awake {on}"),
        }
    }

    pub fn open_with_default(self, path: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::open_with_default(path),
            Platform::Mock => mock::log_action("open", path),
        }
    }

    /// Set an image as the desktop wallpaper on every monitor (blocking; call
    /// from a worker thread).
    pub fn set_wallpaper(self, path: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::set_desktop_wallpaper(path),
            Platform::Mock => mock::log_action("set wallpaper", path),
        }
    }

    /// Set an image as the lock screen (blocking; call from a worker thread).
    pub fn set_lock_screen(self, path: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::set_lock_screen(path),
            Platform::Mock => mock::log_action("set lock screen", path),
        }
    }

    /// Reads photo / video metadata (date taken, size, duration).
    pub fn metadata_provider(self) -> Arc<dyn MetadataProvider> {
        match self {
            Platform::Real => Arc::new(gallery_win::ShellMetadata),
            Platform::Mock => Arc::new(NoMetadata),
        }
    }

    /// Running from the Microsoft Store package. `IG_MOCK_PACKAGED=1` pretends so in mock mode.
    pub fn is_packaged(self) -> bool {
        match self {
            Platform::Real => gallery_win::is_packaged(),
            Platform::Mock => std::env::var("IG_MOCK_PACKAGED").is_ok_and(|v| v == "1"),
        }
    }

    pub fn open_with_registered(self, exe: &Path) -> bool {
        match self {
            Platform::Real => gallery_win::open_with_registered(exe),
            Platform::Mock => mock::open_with_registered(),
        }
    }

    pub fn register_open_with(self, exe: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::register_open_with(exe),
            Platform::Mock => {
                mock::set_open_with_registered(true);
                Ok(())
            }
        }
    }

    pub fn unregister_open_with(self) {
        match self {
            Platform::Real => gallery_win::unregister_open_with(),
            Platform::Mock => mock::set_open_with_registered(false),
        }
    }

    pub fn open_default_apps_settings(self) -> Result<()> {
        match self {
            Platform::Real => gallery_win::open_default_apps_settings(),
            Platform::Mock => mock::log_action("open Default apps settings", Path::new("")),
        }
    }

    pub fn reveal(self, path: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::reveal_in_explorer(path),
            Platform::Mock => mock::log_action("reveal", path),
        }
    }

    pub fn recycle(self, path: &Path) -> Result<()> {
        match self {
            Platform::Real => gallery_win::move_to_recycle_bin(path),
            Platform::Mock => mock::log_action("recycle", path),
        }
    }

    pub fn pick_folder(self, owner: isize, existing: &[PathBuf]) -> Option<PathBuf> {
        match self {
            Platform::Real => gallery_win::pick_folder(owner),
            Platform::Mock => mock::pick_folder(existing),
        }
    }

    /// Start playing `item` in the app, frames fitted to `max_w` x `max_h`
    /// physical pixels. Callbacks arrive on a player thread.
    pub fn open_player(
        self,
        item: &MediaItem,
        max_w: u32,
        max_h: u32,
        autoplay: bool,
        on_frame_ready: impl Fn() + Send + Sync + 'static,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> Result<Player> {
        match self {
            Platform::Real => {
                VideoPlayer::open(&item.path, max_w, max_h, autoplay, on_frame_ready, on_event).map(Player::Real)
            }
            Platform::Mock => {
                let video = MockVideo {
                    id: item.id,
                    width: item.meta.width.unwrap_or(1920),
                    height: item.meta.height.unwrap_or(1080),
                    duration_ms: item.meta.duration_ms.unwrap_or(30_000),
                    fail: std::env::var("IG_MOCK_VIDEO_ERROR").is_ok_and(|v| v == "1"),
                };
                Ok(Player::Mock(MockPlayer::open(video, max_w, max_h, autoplay, on_frame_ready, on_event)))
            }
        }
    }
}

/// An in-app video player: Media Foundation, or the mock test pattern.
/// Dropping it stops playback (and audio) and joins its thread.
pub enum Player {
    Real(VideoPlayer),
    Mock(MockPlayer),
}

macro_rules! dispatch {
    ($self:ident, $p:ident => $e:expr) => {
        match $self {
            Player::Real($p) => $e,
            Player::Mock($p) => $e,
        }
    };
}

impl Player {
    /// The newest frame not yet taken, if any.
    pub fn take_frame(&self) -> Option<Rgba> {
        dispatch!(self, p => p.take_frame())
    }

    pub fn play(&self) {
        dispatch!(self, p => p.play())
    }

    pub fn pause(&self) {
        dispatch!(self, p => p.pause())
    }

    #[allow(dead_code)] // the app tracks state from events; kept for completeness
    pub fn is_playing(&self) -> bool {
        dispatch!(self, p => p.is_playing())
    }

    pub fn seek(&self, position_ms: u64) {
        dispatch!(self, p => p.seek(position_ms))
    }

    pub fn set_volume(&self, volume: f32) {
        dispatch!(self, p => p.set_volume(volume))
    }

    pub fn set_muted(&self, muted: bool) {
        dispatch!(self, p => p.set_muted(muted))
    }

    pub fn set_looping(&self, looping: bool) {
        dispatch!(self, p => p.set_looping(looping))
    }

    pub fn set_rate(&self, rate: f32) {
        dispatch!(self, p => p.set_rate(rate))
    }

    pub fn set_output_size(&self, max_w: u32, max_h: u32) {
        dispatch!(self, p => p.set_output_size(max_w, max_h))
    }
}

/// Roots are stored one path per line.
pub fn parse_roots(s: &str) -> Vec<PathBuf> {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).map(PathBuf::from).collect()
}
