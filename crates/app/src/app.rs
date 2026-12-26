//! Application state and the glue between library events and the UI.
//!
//! All of this lives on the UI thread. Worker threads hand results back with
//! [`post`], which hops onto the event loop and runs against the installed [`App`].

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use gallery_core::folders::{self, FolderNode};
use gallery_core::library::LibraryEvent;
use gallery_core::timeline::{self, Section};
use gallery_core::{Filter, MediaItem, MediaKind, SortKey};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::backend::{keys, Backend, Platform, Startup};
use crate::grid::{GridModel, Nav, ThumbCache};
use crate::scrub::Scrub;
use crate::slideshow::SlideCtl;
use crate::video::VideoCtl;
use crate::viewer::{DecodeWorker, ViewerState};
use crate::viewer_window::Geometry;
use crate::{util, AppWindow, FolderEntry, ScrubTick, Video, ViewerWindow};

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

pub fn install(app: Rc<App>) {
    APP.with(|a| *a.borrow_mut() = Some(app));
}

/// Drop the app (stops the library and worker threads).
pub fn uninstall() {
    let app = APP.with(|a| a.borrow_mut().take());
    if let Some(app) = &app {
        app.slide_shutdown();
    }
    drop(app);
}

/// Run `f` with the app, if it is installed (UI thread only).
pub fn with_app(f: impl FnOnce(&App)) {
    let app = APP.with(|a| a.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

/// Run `f` on the UI thread with the app. Callable from any thread.
pub fn post(f: impl FnOnce(&App) + Send + 'static) {
    if let Err(e) = slint::invoke_from_event_loop(move || with_app(f)) {
        log::debug!("event loop gone: {e}");
    }
}

/// The current gallery view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    All,
    Photos,
    Videos,
    /// Items marked with the heart.
    Favorites,
    /// Photos from today's date in earlier years.
    OnThisDay,
    /// A root or any subfolder, by path (includes everything beneath it).
    Folder(PathBuf),
    /// The folder of a file opened from File Explorer: only the files
    /// directly in it, from `App::opened_items` (not from the library).
    Opened(PathBuf),
}

/// Navigation ids shared with the Slint side.
pub const NAV_ALL: i32 = 0;
pub const NAV_PHOTOS: i32 = 1;
pub const NAV_VIDEOS: i32 = 2;
pub const NAV_FAVORITES: i32 = 3;
pub const NAV_ON_THIS_DAY: i32 = 4;
pub const NAV_FOLDER_BASE: i32 = 10;
pub const NAV_SETTINGS: i32 = 99;
/// `selected-nav` while the opened-folder view is showing (no sidebar item).
pub const NAV_OPENED: i32 = -2;

/// `library-state` values shared with the Slint side.
mod state {
    pub const FIRST_SCAN: i32 = 0;
    pub const READY: i32 = 1;
    pub const EMPTY: i32 = 2;
    pub const STARTING: i32 = 3;
}

pub const TILE_MIN: f32 = 96.0;
pub const TILE_MAX: f32 = 320.0;
pub const TILE_DEFAULT: f32 = 184.0;

pub struct App {
    pub ui: slint::Weak<AppWindow>,
    /// The viewer's own window (kept alive here; hidden while no item is open).
    pub viewer_win: ViewerWindow,
    /// Weak handle to the same window, for the viewer code (`self.vw.upgrade()`).
    pub vw: slint::Weak<ViewerWindow>,
    /// Where the viewer window was last seen (physical pixels), saved in the settings.
    pub(crate) viewer_saved: Cell<Option<Geometry>>,
    pub backend: Backend,
    pub platform: Platform,
    pub grid: Rc<GridModel>,
    pub thumbs: Rc<RefCell<ThumbCache>>,
    pub viewer: RefCell<ViewerState>,
    pub decoder: DecodeWorker,
    pub video: VideoCtl,
    pub(crate) slide: SlideCtl,
    pub(crate) all_items: RefCell<Arc<Vec<MediaItem>>>,
    roots: RefCell<Vec<PathBuf>>,
    pub(crate) view: RefCell<View>,
    /// Items of the opened-folder view and their session ids (see `opened.rs`).
    pub(crate) opened: RefCell<crate::opened::OpenedState>,
    /// The library was started without a scan; run it when a library view is first shown.
    pending_scan: Cell<bool>,
    /// Folder tree built from the items; rebuilt whenever they change.
    tree: RefCell<Vec<FolderNode>>,
    /// Folders the user has expanded in the sidebar. Not saved: every launch
    /// starts with the tree collapsed.
    expanded: RefCell<HashSet<PathBuf>>,
    sort: Cell<SortKey>,
    columns: Cell<usize>,
    tile_px: Cell<f32>,
    top_row: Cell<usize>,
    /// Mosaic layout (aspect-ratio rows) instead of the square-tile grid.
    mosaic: Cell<bool>,
    /// Videos open in the system's default player instead of the in-app one.
    video_launch: Cell<bool>,
    /// The viewer's mouse wheel zooms (instead of stepping items).
    wheel_zoom: Cell<bool>,
    /// Timeline scrubber geometry, rebuilt on each layout change.
    scrub: RefCell<Scrub>,
    /// Row the scrubber last jumped to (avoids repeating the same jump).
    scrub_row: Cell<usize>,
    scanning: Cell<bool>,
    got_items: Cell<bool>,
    /// A favorite was removed in the Favorites view while the viewer was open;
    /// the view is rebuilt when the viewer closes.
    pub(crate) favs_dirty: Cell<bool>,
    /// "On this day" sections for the current items (indices into `all_items`).
    otd: RefCell<Vec<Section>>,
    /// Day (ISO date) the banner was hidden.
    otd_dismissed: RefCell<String>,
    /// Item ids whose thumbnails the banner shows.
    banner_ids: RefCell<Vec<i64>>,
    /// The gallery window's native handle (0 until it is shown).
    pub(crate) hwnd: Cell<isize>,
    pub(crate) dark: bool,
}

/// Today's date. `IG_TODAY=YYYY-MM-DD` overrides it (to try "On this day").
fn today() -> chrono::NaiveDate {
    std::env::var("IG_TODAY")
        .ok()
        .and_then(|v| chrono::NaiveDate::parse_from_str(v.trim(), "%Y-%m-%d").ok())
        .unwrap_or_else(|| chrono::Local::now().date_naive())
}

impl App {
    pub fn new(ui: &AppWindow, vw: &ViewerWindow, backend: Backend, dark: bool, hwnd: isize) -> Rc<App> {
        // ~2,000 thumbnails, and never more than 384 MiB of pixels.
        let thumbs = Rc::new(RefCell::new(ThumbCache::new(2000, 384 << 20)));
        let request = Box::new(|id: i64, path: &std::path::Path| {
            log::debug!("thumbnail request {id}");
            with_app(|a| a.backend.request_thumbnail(id, path))
        });
        let grid = Rc::new(GridModel::new(thumbs.clone(), request));
        grid.set_dark(dark);
        ui.set_rows(ModelRc::from(grid.clone()));
        let platform = backend.platform();
        Rc::new(App {
            ui: ui.as_weak(),
            viewer_win: vw.clone_strong(),
            vw: vw.as_weak(),
            viewer_saved: Cell::new(None),
            platform,
            decoder: DecodeWorker::new(platform),
            backend,
            grid,
            thumbs,
            viewer: RefCell::new(ViewerState::default()),
            video: VideoCtl::default(),
            slide: SlideCtl::default(),
            all_items: RefCell::new(Arc::new(Vec::new())),
            roots: RefCell::new(Vec::new()),
            view: RefCell::new(View::All),
            opened: RefCell::new(Default::default()),
            pending_scan: Cell::new(false),
            tree: RefCell::new(Vec::new()),
            expanded: RefCell::new(HashSet::new()),
            sort: Cell::new(SortKey::Taken),
            columns: Cell::new(1),
            tile_px: Cell::new(TILE_DEFAULT),
            top_row: Cell::new(0),
            mosaic: Cell::new(false),
            video_launch: Cell::new(false),
            wheel_zoom: Cell::new(false),
            scrub: RefCell::new(Scrub::default()),
            scrub_row: Cell::new(usize::MAX),
            scanning: Cell::new(true),
            got_items: Cell::new(false),
            favs_dirty: Cell::new(false),
            otd: RefCell::new(Vec::new()),
            otd_dismissed: RefCell::new(String::new()),
            banner_ids: RefCell::new(Vec::new()),
            hwnd: Cell::new(hwnd),
            dark,
        })
    }

    /// Apply settings read at startup.
    pub fn apply_startup(&self, startup: Startup) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = &startup.settings;
        let sort = match s.get(keys::SORT).map(String::as_str) {
            Some("modified") => SortKey::Modified,
            Some("name") => SortKey::Name,
            _ => SortKey::Taken,
        };
        self.sort.set(sort);
        ui.set_sort_index(match sort {
            SortKey::Modified => 1,
            SortKey::Name => 2,
            SortKey::Taken => 0,
        });
        let mosaic = matches!(s.get(keys::VIEW_MODE).map(String::as_str), Some("mosaic"));
        self.mosaic.set(mosaic);
        self.grid.set_mosaic(mosaic);
        ui.set_view_mode(if mosaic { 1 } else { 0 });
        let video_launch = matches!(s.get(keys::VIDEO_LAUNCH).map(String::as_str), Some("external"));
        self.video_launch.set(video_launch);
        ui.set_video_launch(if video_launch { 1 } else { 0 });
        let wheel_zoom = matches!(s.get(keys::WHEEL_ACTION).map(String::as_str), Some("zoom"));
        self.wheel_zoom.set(wheel_zoom);
        ui.set_wheel_action(if wheel_zoom { 1 } else { 0 });
        if let Some(vw) = self.vw.upgrade() {
            vw.global::<crate::Zoom>().set_wheel_zooms(wheel_zoom);
        }
        let tile = s
            .get(keys::TILE_SIZE)
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(TILE_DEFAULT)
            .clamp(TILE_MIN, TILE_MAX);
        ui.set_tile_size(tile);
        self.apply_thumb_size(tile, ui.window().scale_factor());
        ui.set_nav_collapsed(matches!(s.get(keys::NAV_COLLAPSED).map(String::as_str), Some("1") | Some("true")));
        // The grid may have been laid out before the app was installed.
        let columns = ui.get_columns().max(1) as usize;
        self.columns.set(columns);
        self.grid.relayout(columns, &|s, c| self.backend.layout_rows(s, c));
        self.viewer_saved.set(s.get(keys::VIEWER_WINDOW).and_then(|v| Geometry::decode(v)));
        self.load_video_prefs(&startup.settings);
        self.load_slide_prefs(&startup.settings);
        *self.otd_dismissed.borrow_mut() = s.get(keys::OTD_DISMISSED).cloned().unwrap_or_default();
        *self.roots.borrow_mut() = startup.roots;
        self.scanning.set(!startup.scan_deferred);
        self.pending_scan.set(startup.scan_deferred);
        self.refresh_counts();
        self.update_status();
        self.update_view_header();
        self.refresh_default_app();
        // Dev aid for screenshots: IG_START_PAGE=settings|photos|videos.
        match std::env::var("IG_START_PAGE").as_deref() {
            Ok("settings") => self.select_nav(NAV_SETTINGS),
            Ok("photos") => self.select_nav(NAV_PHOTOS),
            Ok("videos") => self.select_nav(NAV_VIDEOS),
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Library events

    pub fn on_library_event(&self, ev: LibraryEvent) {
        match ev {
            LibraryEvent::Items(items) => {
                *self.all_items.borrow_mut() = items;
                self.got_items.set(true);
                self.refresh_counts();
                // The opened folder is not part of the library; leave it alone.
                if !self.in_opened_view() {
                    self.regroup(true);
                }
                self.update_status();
                self.maybe_open_first_video();
            }
            LibraryEvent::Progress { done, total } => {
                self.scanning.set(true);
                if let Some(ui) = self.ui.upgrade() {
                    if total > 0 {
                        ui.set_scan_text(
                            format!("Scanning\u{2026} {} / {}", util::thousands(done), util::thousands(total)).into(),
                        );
                        ui.set_scan_progress((done as f32 / total as f32).clamp(0.0, 1.0));
                    }
                }
                self.update_status();
            }
            LibraryEvent::ScanFinished => {
                self.scanning.set(false);
                self.update_status();
            }
            LibraryEvent::Error(msg) => self.show_error(msg),
        }
    }

    pub fn on_thumbnail(&self, id: i64, result: Result<SharedPixelBuffer<Rgba8Pixel>, String>) {
        match result {
            Ok(buffer) => {
                let bytes = buffer.width() as usize * buffer.height() as usize * 4;
                let img = Image::from_rgba8(buffer);
                self.grid.on_thumbnail(id, Some((img.clone(), bytes)));
                if self.banner_ids.borrow().contains(&id) {
                    self.refresh_banner_thumbs();
                }
                // The viewer shows the thumbnail while the full image loads.
                let show_in_viewer = {
                    let v = self.viewer.borrow();
                    v.open && v.id == id
                };
                if show_in_viewer {
                    if let Some(vw) = self.vw.upgrade() {
                        if vw.get_viewer_loading() {
                            vw.set_viewer_image(img);
                        }
                    }
                }
            }
            Err(e) => {
                log::debug!("thumbnail {id} failed: {e}");
                self.grid.on_thumbnail(id, None);
            }
        }
    }

    fn update_status(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let empty = self.all_items.borrow().is_empty();
        let st = if self.in_opened_view() {
            state::READY
        } else if !self.got_items.get() {
            state::STARTING
        } else if !empty {
            state::READY
        } else if self.scanning.get() {
            state::FIRST_SCAN
        } else {
            state::EMPTY
        };
        ui.set_library_state(st);
        ui.set_scanning(self.scanning.get());
        if !self.scanning.get() {
            ui.set_scan_text("".into());
            ui.set_scan_progress(-1.0);
        } else if ui.get_scan_text().is_empty() {
            ui.set_scan_text("Scanning\u{2026}".into());
        }
    }

    fn refresh_counts(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let items = self.all_items.borrow().clone();
        let videos = items.iter().filter(|i| i.kind == MediaKind::Video).count();
        ui.set_count_all(util::thousands(items.len()).into());
        ui.set_count_photos(util::thousands(items.len() - videos).into());
        ui.set_count_videos(util::thousands(videos).into());
        self.refresh_otd();
        *self.tree.borrow_mut() = folders::build_tree(&self.roots.borrow(), &items);
        // The selected folder may be gone (root removed, nothing left beneath it).
        let gone = match &*self.view.borrow() {
            View::Folder(p) => folders::find(&self.tree.borrow(), p).is_none(),
            _ => false,
        };
        if gone {
            self.select_nav(NAV_ALL);
        }
        self.refresh_folder_rows();
    }

    /// Favorites count, "On this day" matches and the banner.
    fn refresh_otd(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let items = self.all_items.borrow().clone();
        let favorites = items.iter().filter(|i| i.favorite).count();
        let sections = timeline::on_this_day(&items, self.date_sort(), today(), &chrono::Local);
        let matches: usize = sections.iter().map(|s| s.items.len()).sum();
        ui.set_count_favorites(util::thousands(favorites).into());
        ui.set_count_otd(if matches > 0 { util::thousands(matches) } else { String::new() }.into());
        *self.otd.borrow_mut() = sections;
        self.refresh_banner();
    }

    fn refresh_favorite_count(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let n = self.all_items.borrow().iter().filter(|i| i.favorite).count();
            ui.set_count_favorites(util::thousands(n).into());
        }
    }

    /// The "On this day" banner above the All view: text, and thumbnails of the first few.
    fn refresh_banner(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let sections = self.otd.borrow();
        let hidden = *self.otd_dismissed.borrow() == today().to_string();
        let show = !sections.is_empty() && !hidden;
        ui.set_otd_visible(show);
        if !show {
            self.banner_ids.borrow_mut().clear();
            return;
        }
        let items = self.all_items.borrow();
        ui.set_otd_text(format!("On this day \u{00B7} {}", timeline::on_this_day_summary(&sections, &items)).into());
        let ids: Vec<i64> = sections.iter().flat_map(|s| &s.items).take(4).filter_map(|&i| items.get(i)).map(|it| it.id).collect();
        drop(items);
        drop(sections);
        *self.banner_ids.borrow_mut() = ids;
        self.refresh_banner_thumbs();
    }

    /// Fill the banner's thumbnails from the cache; request the missing ones.
    fn refresh_banner_thumbs(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let ids = self.banner_ids.borrow().clone();
        let all = self.all_items.borrow().clone();
        let mut images = Vec::with_capacity(ids.len());
        for id in ids {
            let mut thumbs = self.thumbs.borrow_mut();
            if let Some(img) = thumbs.get(id) {
                images.push(img);
                continue;
            }
            images.push(Image::default());
            if thumbs.needs_request(id) {
                if let Some(item) = all.iter().find(|i| i.id == id) {
                    let want = thumbs.want;
                    thumbs.pending.insert(id, want);
                    drop(thumbs);
                    self.backend.request_thumbnail(id, &item.path);
                }
            }
        }
        ui.set_otd_thumbs(ModelRc::new(VecModel::from(images)));
    }

    /// The banner's close button: hide it until tomorrow.
    pub fn dismiss_otd(&self) {
        let day = today().to_string();
        self.backend.set_setting(keys::OTD_DISMISSED, &day);
        *self.otd_dismissed.borrow_mut() = day;
        self.refresh_banner();
    }

    /// Toggle the heart of the tile at `flat` (grid key).
    pub fn toggle_favorite_focused(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !ui.get_show_focus() {
            return;
        }
        if let Some(item) = usize::try_from(ui.get_focused_flat()).ok().and_then(|f| self.grid.item_at(f)) {
            self.set_favorite(&item, !item.favorite);
        }
    }

    /// Toggle the heart of the item in the viewer.
    pub fn viewer_favorite(&self) {
        if let Some(item) = self.current_item() {
            self.set_favorite(&item, !item.favorite);
        }
    }

    /// Mark or unmark `item` as a favorite everywhere: library, lists, tile, viewer.
    fn set_favorite(&self, item: &MediaItem, favorite: bool) {
        if item.id <= 0 || item.favorite == favorite {
            return; // files opened from Explorer are not in the library
        }
        self.backend.set_favorite(item.path.clone(), favorite);
        if let Some(it) = Arc::make_mut(&mut *self.all_items.borrow_mut()).iter_mut().find(|i| i.id == item.id) {
            it.favorite = favorite;
        }
        self.grid.set_favorite(item.id, favorite);
        self.refresh_favorite_count();
        if let Some(vw) = self.vw.upgrade() {
            if self.viewer.borrow().open && self.viewer.borrow().id == item.id {
                vw.set_viewer_favorite(favorite);
            }
        }
        // Unfavoriting inside Favorites removes the item from the view; with the
        // viewer open that waits until it closes, so the picture stays put.
        if !favorite && *self.view.borrow() == View::Favorites {
            if self.viewer_is_open() {
                self.favs_dirty.set(true);
            } else {
                self.regroup(true);
            }
        }
    }

    /// Push the visible tree rows (and the plain root list for Settings) to the UI.
    fn refresh_folder_rows(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let selected = match &*self.view.borrow() {
            View::Folder(p) => Some(p.clone()),
            _ => None,
        };
        let entry = |r: &folders::FolderRow| FolderEntry {
            name: r.name.clone().into(),
            path: r.path.to_string_lossy().into_owned().into(),
            count: util::thousands(r.count).into(),
            depth: r.depth as i32,
            has_children: r.has_children,
            expanded: r.expanded,
            selected: selected.as_ref() == Some(&r.path),
            removable: r.depth == 0,
        };
        let rows = folders::flatten_visible(&self.tree.borrow(), &self.expanded.borrow());
        let roots: Vec<FolderEntry> = self.tree.borrow().iter().map(|n| {
            entry(&folders::FolderRow {
                path: n.path.clone(),
                name: n.name.clone(),
                depth: 0,
                count: n.count,
                has_children: false,
                expanded: false,
            })
        }).collect();
        ui.set_folders(ModelRc::new(VecModel::from(rows.iter().map(entry).collect::<Vec<_>>())));
        ui.set_roots(ModelRc::new(VecModel::from(roots)));
    }

    /// Rebuild sections and rows for the current view. With `keep_position`
    /// the scroll position, focus and viewer stay on the same items.
    pub(crate) fn regroup(&self, keep_position: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let all = self.all_items.borrow().clone();
        let (items, filter) = match &*self.view.borrow() {
            View::All | View::OnThisDay => (all, Filter::All),
            View::Photos => (all, Filter::Photos),
            View::Videos => (all, Filter::Videos),
            View::Favorites => (Arc::new(all.iter().filter(|it| it.favorite).cloned().collect()), Filter::All),
            View::Folder(dir) => (Arc::new(all.iter().filter(|it| it.path.starts_with(dir)).cloned().collect()), Filter::All),
            View::Opened(_) => (self.opened.borrow().items.clone(), Filter::All),
        };
        let focused_id = usize::try_from(ui.get_focused_flat()).ok().and_then(|f| self.grid.item_at(f)).map(|it| it.id);
        // At the very top, stay at the top: new items (e.g. arriving during a
        // scan) appear above instead of pushing the view down.
        let anchor_id = (self.top_row.get() > 0)
            .then(|| self.grid.first_flat_of_row(self.top_row.get()))
            .flatten()
            .and_then(|f| self.grid.item_at(f))
            .map(|it| it.id);

        let started = std::time::Instant::now();
        let sections = if matches!(&*self.view.borrow(), View::OnThisDay) {
            timeline::on_this_day(&items, self.date_sort(), today(), &chrono::Local)
        } else {
            self.backend.group_by_month(&items, self.sort.get(), filter)
        };
        self.favs_dirty.set(false);
        self.grid.set_content(items, sections, &|s, c| self.backend.layout_rows(s, c));
        ui.invoke_reset_top();
        log::debug!("regrouped {} items in {:?}", self.grid.len(), started.elapsed());

        self.update_view_header();
        let n = self.grid.len();
        ui.set_focused_flat(
            focused_id
                .and_then(|id| self.grid.flat_of_id(id))
                .map(|f| f as i32)
                .unwrap_or(if keep_position { ui.get_focused_flat().min(n as i32 - 1) } else { -1 }),
        );

        if keep_position {
            match anchor_id.and_then(|id| self.grid.flat_of_id(id)).and_then(|f| self.grid.row_of_flat(f)) {
                Some(row) => self.top_row.set(row),
                None => {
                    self.top_row.set(0);
                    ui.invoke_scroll_to_top();
                }
            }
        } else {
            self.top_row.set(0);
            ui.invoke_scroll_to_top();
        }
        self.update_sticky();
        self.refresh_scrubber(true);

        // Keep the viewer on its item; if it vanished, show its neighbour.
        let (open, id, flat) = {
            let v = self.viewer.borrow();
            (v.open, v.id, v.flat)
        };
        if open {
            match self.grid.flat_of_id(id) {
                Some(f) => {
                    self.viewer.borrow_mut().flat = f;
                    self.viewer_win.set_viewer_position(format!("{} of {}", util::thousands(f + 1), util::thousands(n)).into());
                    self.viewer_win.set_viewer_has_prev(f > 0);
                    self.viewer_win.set_viewer_has_next(f + 1 < n);
                }
                // Nothing left to show: the gallery takes over (it may not be shown yet).
                None if n == 0 => {
                    self.show_main_window();
                    self.close_viewer()
                }
                None => self.show_viewer_at(flat.min(n - 1)),
            }
        }
    }

    fn update_view_header(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let n = self.grid.len();
        let (title, noun) = match &*self.view.borrow() {
            View::All => ("All".to_string(), if n == 1 { "item" } else { "items" }),
            View::Photos => ("Photos".to_string(), if n == 1 { "photo" } else { "photos" }),
            View::Videos => ("Videos".to_string(), if n == 1 { "video" } else { "videos" }),
            View::Favorites => ("Favorites".to_string(), if n == 1 { "item" } else { "items" }),
            View::OnThisDay => ("On this day".to_string(), if n == 1 { "item" } else { "items" }),
            View::Folder(p) | View::Opened(p) => (util::folder_name(p), if n == 1 { "item" } else { "items" }),
        };
        let count = format!("{} {noun}", util::thousands(n));
        let trail = match &*self.view.borrow() {
            View::Folder(p) => util::folder_trail(&self.roots.borrow(), p),
            View::Opened(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        };
        ui.set_view_title(title.into());
        // The count comes first for an opened folder: its full path is long
        // and gets elided.
        let opened = self.in_opened_view();
        ui.set_view_subtitle(match trail {
            Some(t) if opened => format!("{count} \u{00B7} {t}"),
            Some(t) => format!("{t} \u{00B7} {count}"),
            None => count,
        }.into());
        ui.set_view_empty(n == 0);
        let empty_text = match &*self.view.borrow() {
            View::Photos => "No photos here yet",
            View::Videos => "No videos here yet",
            View::Folder(_) | View::Opened(_) => "Nothing in this folder yet",
            View::Favorites => "No favorites yet",
            View::OnThisDay => "Nothing from this day in earlier years",
            View::All => "Nothing here yet",
        };
        ui.set_view_empty_text(empty_text.into());
        let empty_body = match &*self.view.borrow() {
            View::Favorites => "Open a photo or video and click the heart, or press H, and it shows up here.",
            View::OnThisDay => "Check back tomorrow.",
            View::Folder(_) | View::Opened(_) => "When this folder has photos or videos, they show up here.",
            _ => "Photos and videos you add to your folders show up here automatically.",
        };
        ui.set_view_empty_body(empty_body.into());
    }

    fn update_sticky(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        match self.grid.section_of_row(self.top_row.get()) {
            Some((title, count)) => {
                ui.set_sticky_title(title.into());
                ui.set_sticky_subtitle(util::items_label(count).into());
            }
            None => {
                ui.set_sticky_title("".into());
                ui.set_sticky_subtitle("".into());
            }
        }
    }

    pub fn show_error(&self, msg: String) {
        log::warn!("{msg}");
        if let Some(ui) = self.ui.upgrade() {
            ui.set_error_text(msg.into());
        }
    }

    /// Set the photo in the viewer as the desktop wallpaper (photos only).
    pub fn viewer_set_background(&self) {
        self.viewer_apply_to_windows(true);
    }

    /// Set the photo in the viewer as the lock screen image (photos only).
    pub fn viewer_set_lock_screen(&self) {
        self.viewer_apply_to_windows(false);
    }

    /// Wallpaper or lock screen, from the viewer's toolbar. Runs on a worker
    /// thread; failures surface as the usual error toast.
    fn viewer_apply_to_windows(&self, background: bool) {
        let Some(item) = self.current_item() else { return };
        if item.kind != MediaKind::Photo {
            return; // videos are not wallpaper material
        }
        let platform = self.platform;
        let name = util::file_name(&item.path);
        let what = if background { "desktop background" } else { "lock screen" };
        thread::spawn(move || {
            let r = if background { platform.set_wallpaper(&item.path) } else { platform.set_lock_screen(&item.path) };
            if let Err(e) = r {
                let msg = format!("Couldn't set {name} as the {what}: {e:#}");
                post(move |app| app.show_error(msg));
            }
        });
    }

    // -----------------------------------------------------------------------
    // UI callbacks

    pub fn select_nav(&self, id: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        // -1: back to the current gallery view (e.g. Esc in Settings).
        let current = self.view.borrow().clone();
        let (id, view) = match id {
            -1 => match current {
                View::All => (NAV_ALL, View::All),
                View::Photos => (NAV_PHOTOS, View::Photos),
                View::Videos => (NAV_VIDEOS, View::Videos),
                View::Favorites => (NAV_FAVORITES, View::Favorites),
                View::OnThisDay => (NAV_ON_THIS_DAY, View::OnThisDay),
                View::Folder(p) => (NAV_FOLDER_BASE, View::Folder(p)),
                View::Opened(p) => (NAV_OPENED, View::Opened(p)),
            },
            NAV_SETTINGS => {
                ui.set_selected_nav(id);
                ui.set_settings_open(true);
                return;
            }
            NAV_ALL => (id, View::All),
            NAV_PHOTOS => (id, View::Photos),
            NAV_VIDEOS => (id, View::Videos),
            NAV_FAVORITES => (id, View::Favorites),
            NAV_ON_THIS_DAY => (id, View::OnThisDay),
            _ => return,
        };
        self.show_view(&ui, id, view);
    }

    /// Select a folder (root or subfolder) by path.
    pub fn select_folder(&self, path: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let path = PathBuf::from(path);
        let has_children = match folders::find(&self.tree.borrow(), &path) {
            Some(n) => !n.children.is_empty(),
            None => return,
        };
        let already_selected = *self.view.borrow() == View::Folder(path.clone());
        let expanded = self.expanded.borrow().contains(&path);
        self.show_view(&ui, NAV_FOLDER_BASE, View::Folder(path.clone()));
        // Explorer style: a click opens a collapsed folder; clicking the
        // already-selected folder toggles it.
        if has_children && (already_selected || !expanded) {
            self.toggle_folder(&path.to_string_lossy());
        }
    }

    fn show_view(&self, ui: &AppWindow, id: i32, view: View) {
        ui.set_selected_nav(id);
        ui.set_settings_open(false);
        if self.viewer_is_open() {
            self.close_viewer();
        }
        let to_library = !matches!(view, View::Opened(_));
        if view != *self.view.borrow() {
            // Leaving the opened folder drops it.
            if self.in_opened_view() {
                self.opened.borrow_mut().clear();
            }
            *self.view.borrow_mut() = view;
            ui.set_show_focus(false);
            ui.set_focused_flat(-1);
            self.backend.clear_pending_thumbnails();
            self.thumbs.borrow_mut().pending.clear(); // in-flight results still arrive
            self.regroup(false);
            self.refresh_folder_rows();
        }
        self.refresh_banner_thumbs();
        if to_library {
            self.start_pending_scan();
        }
    }

    pub(crate) fn in_opened_view(&self) -> bool {
        matches!(&*self.view.borrow(), View::Opened(_))
    }

    /// First time a library view is shown after opening a single file: scan now.
    pub(crate) fn start_pending_scan(&self) {
        if self.pending_scan.replace(false) {
            log::info!("starting the library scan (a library view was opened)");
            self.scanning.set(true);
            self.backend.rescan();
            self.update_status();
        }
    }

    /// Expand or collapse a folder in the sidebar.
    pub fn toggle_folder(&self, path: &str) {
        let path = PathBuf::from(path);
        {
            let mut ex = self.expanded.borrow_mut();
            if !ex.remove(&path) {
                ex.insert(path);
            }
        }
        self.refresh_folder_rows();
    }

    pub fn nav_toggled(&self, collapsed: bool) {
        self.backend.set_setting(keys::NAV_COLLAPSED, if collapsed { "1" } else { "0" });
    }

    pub fn set_sort(&self, index: i32) {
        let sort = match index {
            1 => SortKey::Modified,
            2 => SortKey::Name,
            _ => SortKey::Taken,
        };
        if sort == self.sort.get() {
            return;
        }
        self.sort.set(sort);
        let value = match sort {
            SortKey::Modified => "modified",
            SortKey::Name => "name",
            SortKey::Taken => "taken",
        };
        self.backend.set_setting(keys::SORT, value);
        self.refresh_otd();
        self.backend.clear_pending_thumbnails();
        self.thumbs.borrow_mut().pending.clear(); // in-flight results still arrive
        self.regroup(false);
    }

    /// The sort key that places a date on the timeline: the name sort has no
    /// date, so date-based views ("On this day") use the "taken" rule.
    fn date_sort(&self) -> SortKey {
        match self.sort.get() {
            SortKey::Name => SortKey::Taken,
            key => key,
        }
    }

    /// Grid (square tiles) or mosaic (aspect-ratio rows).
    pub fn set_view_mode(&self, index: i32) {
        let mosaic = index == 1;
        if mosaic == self.mosaic.get() {
            return;
        }
        self.mosaic.set(mosaic);
        self.grid.set_mosaic(mosaic);
        self.backend.set_setting(keys::VIEW_MODE, if mosaic { "mosaic" } else { "grid" });
        self.regroup(false);
    }

    /// Play videos in the app, or open them with the system's default player.
    pub fn set_video_launch(&self, index: i32) {
        let external = index == 1;
        if external == self.video_launch.get() {
            return;
        }
        self.video_launch.set(external);
        self.backend.set_setting(keys::VIDEO_LAUNCH, if external { "external" } else { "internal" });
    }

    /// What the viewer's mouse wheel does: step items or zoom.
    pub fn set_wheel_action(&self, index: i32) {
        let zoom = index == 1;
        if zoom == self.wheel_zoom.get() {
            return;
        }
        self.wheel_zoom.set(zoom);
        self.backend.set_setting(keys::WHEEL_ACTION, if zoom { "zoom" } else { "navigate" });
        if let Some(vw) = self.vw.upgrade() {
            vw.global::<crate::Zoom>().set_wheel_zooms(zoom);
        }
    }

    pub fn commit_tile_size(&self, size: f32) {
        let size = size.clamp(TILE_MIN, TILE_MAX);
        self.backend.set_setting(keys::TILE_SIZE, &format!("{}", size.round()));
    }

    /// Thumbnail size for the current tile width and screen. If it changed,
    /// later requests use it; if it grew, the visible rows are upgraded.
    fn apply_thumb_size(&self, tile_px: f32, scale: f32) {
        let size = crate::util::thumb_px(tile_px, scale);
        if size == self.thumbs.borrow().want && size == self.backend.thumbnail_size() {
            return;
        }
        let grew = size > self.thumbs.borrow().want;
        log::debug!("thumbnail size {} -> {size} (tile {tile_px}px, scale {scale})", self.backend.thumbnail_size());
        self.backend.set_thumbnail_size(size);
        self.thumbs.borrow_mut().want = size;
        if !grew {
            return;
        }
        // Queued jobs would run at the new size anyway, but the cache would
        // not know it: drop them and re-evaluate what is on screen.
        self.backend.clear_pending_thumbnails();
        self.thumbs.borrow_mut().pending.clear();
        let Some(ui) = self.ui.upgrade() else { return };
        let first = self.top_row.get();
        let last = self.grid.last_row_covering(first, ui.get_grid_view_height(), self.tile_px.get());
        self.grid.request_upgrades(first, last + 1);
    }

    pub fn columns_changed(&self, columns: i32, tile_px: f32) {
        let columns = columns.max(1) as usize;
        if tile_px.is_finite() && tile_px > 0.0 {
            self.tile_px.set(tile_px);
            if let Some(ui) = self.ui.upgrade() {
                self.apply_thumb_size(tile_px, ui.window().scale_factor());
            }
        }
        if columns == self.columns.get() {
            return;
        }
        let anchor = (self.top_row.get() > 0).then(|| self.grid.first_flat_of_row(self.top_row.get())).flatten();
        let started = std::time::Instant::now();
        self.columns.set(columns);
        self.grid.relayout(columns, &|s, c| self.backend.layout_rows(s, c));
        if std::env::var_os("IG_FRAMETIMES").is_some() {
            eprintln!("relayout_ms {:.2} columns {columns}", started.elapsed().as_secs_f64() * 1000.0);
        }
        let Some(ui) = self.ui.upgrade() else { return };
        ui.invoke_reset_top();
        // Keep the same photos at the top of the window. The ListView only
        // knows its new height after a layout pass, and a scroll offset set
        // before that is clamped (deep positions fell back to the top), so
        // the scroll is applied on the next event-loop turn.
        match anchor.and_then(|f| self.grid.row_of_flat(f)) {
            Some(row) => {
                self.top_row.set(row);
                slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
                    with_app(|a| a.restore_scroll(columns, row));
                });
            }
            None => self.top_row.set(0),
        }
        self.update_sticky();
        self.refresh_scrubber(true);
    }

    /// Scroll `row` to the top after a column change (see `columns_changed`).
    fn restore_scroll(&self, columns: usize, row: usize) {
        if self.columns.get() != columns {
            return; // superseded by a newer relayout
        }
        let Some(ui) = self.ui.upgrade() else { return };
        self.scroll_row_to_top(&ui, row);
    }

    fn scroll_row_to_top(&self, ui: &AppWindow, row: usize) {
        let tile_px = self.tile_px.get();
        let height = ui.get_grid_view_height();
        // Near the top the ListView's own row positions are exact.
        if row < 3 {
            let (y, _) = self.grid.row_offset(row, tile_px);
            ui.invoke_set_scroll(-y);
        } else {
            // Further down, let the ListView place a row it has not laid out
            // yet: bottom-aligning the last row of a page that starts at `row`
            // leaves `row` as the one at the top edge.
            ui.invoke_set_scroll(0.0);
            ui.invoke_ensure_row(self.grid.last_row_covering(row, height, tile_px) as i32);
        }
    }

    pub fn top_row_changed(&self, row: i32) {
        let row = row.max(0) as usize;
        if row != self.top_row.get() {
            self.top_row.set(row);
            self.update_sticky();
            self.update_scrub_pos();
        }
    }

    // --- timeline scrubber ---------------------------------------------------

    /// Space the track leaves above/below the label area (matches grid.slint:
    /// 52 px top, 12 px bottom, 8 px inner padding at each end).
    const SCRUB_TRACK_PAD: f32 = 52.0 + 12.0 + 16.0;
    /// Smallest distance between two year labels, in px.
    const SCRUB_LABEL_GAP: f32 = 22.0;

    /// Rebuild the scrubber's table after the rows changed, or just rescale
    /// it (`rebuild == false`) after the tile size or window height changed.
    fn refresh_scrubber(&self, rebuild: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let view = ui.get_grid_view_height();
        if rebuild {
            self.scrub_row.set(usize::MAX);
            let (rows, titles, total) = self.grid.header_layout();
            *self.scrub.borrow_mut() = Scrub::new(rows, titles, total, self.tile_px.get(), view);
        } else {
            self.scrub.borrow_mut().set_metrics(self.tile_px.get(), view);
        }
        let s = self.scrub.borrow();
        let track = (view - Self::SCRUB_TRACK_PAD).max(0.0);
        let ticks: Vec<ScrubTick> =
            s.ticks(track, Self::SCRUB_LABEL_GAP).into_iter().map(|t| ScrubTick { label: t.label.into(), frac: t.frac }).collect();
        ui.set_scrub_ticks(ModelRc::new(VecModel::from(ticks)));
        ui.set_scrub_visible(s.is_useful());
        ui.set_scrub_pos(s.frac_of_row(self.top_row.get()));
    }

    fn update_scrub_pos(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_scrub_pos(self.scrub.borrow().frac_of_row(self.top_row.get()));
        }
    }

    /// The grid's tile size or height changed (window resize, zoom).
    pub fn layout_metrics(&self, tile_px: f32, view: f32) {
        if tile_px.is_finite() && tile_px > 0.0 && view.is_finite() {
            self.tile_px.set(tile_px);
            self.refresh_scrubber(false);
        }
    }

    /// The pointer is over the track at `frac`: show the month there.
    pub fn scrub_hover(&self, frac: f32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let title = self.scrub.borrow().title_at(frac).unwrap_or_default().to_string();
        ui.set_scrub_label(title.into());
    }

    /// Drag or click on the track: jump the grid to `frac`.
    pub fn scrub_seek(&self, frac: f32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let target = self.scrub.borrow().seek(frac).map(|(row, t)| (row, t.to_string()));
        let Some((row, title)) = target else { return };
        ui.set_scrub_label(title.into());
        if row != self.scrub_row.get() {
            self.scrub_row.set(row);
            self.scroll_row_to_top(&ui, row);
        }
    }

    pub fn grid_nav(&self, code: i32, page_rows: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        let n = self.grid.len();
        if n == 0 {
            return;
        }
        let current = usize::try_from(ui.get_focused_flat()).ok().filter(|&f| f < n);
        if code == 8 {
            // Enter
            if let Some(f) = current {
                self.open_flat(f);
            }
            return;
        }
        let Some(nav) = Nav::from_code(code) else { return };
        let target = match current {
            Some(f) if ui.get_show_focus() => self.grid.navigate(f, nav, page_rows.max(1) as usize),
            Some(f) => Some(f),
            None => self.grid.first_flat_of_row(self.top_row.get()).or(Some(0)),
        };
        let Some(target) = target else { return };
        log::debug!("grid nav {nav:?}: {current:?} -> {target}");
        ui.set_focused_flat(target as i32);
        ui.set_show_focus(true);
        if let Some(row) = self.grid.row_of_flat(target) {
            let upward = matches!(nav, Nav::Up | Nav::PageUp | Nav::Home | Nav::Left);
            if upward && row > 0 && self.grid.is_header(row - 1) {
                ui.invoke_ensure_row(row as i32 - 1);
            } else {
                ui.invoke_ensure_row(row as i32);
            }
        }
    }

    pub fn tile_activated(&self, flat: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_show_focus(false);
        if let Ok(f) = usize::try_from(flat) {
            self.open_flat(f);
        }
    }

    /// Open the item at `flat` (a tile click or Enter): a video goes straight
    /// to the external player when the setting asks for that; everything else
    /// opens the viewer. Slideshows call `show_viewer_at` directly and are not
    /// affected.
    fn open_flat(&self, flat: usize) {
        if self.video_launch.get() && self.grid.is_video_at(flat) {
            self.launch_video_externally(flat);
            return;
        }
        self.show_viewer_at(flat);
    }

    /// Hand a video to the system's default video player.
    fn launch_video_externally(&self, flat: usize) {
        let Some(item) = self.grid.item_at(flat) else { return };
        let platform = self.platform;
        let name = util::file_name(&item.path);
        thread::spawn(move || {
            if let Err(e) = platform.open_with_default(&item.path) {
                let msg = format!("Couldn't open {name} with the default video player: {e:#}");
                post(move |app| app.show_error(msg));
            }
        });
    }

    pub fn rescan(&self) {
        self.pending_scan.set(false);
        self.grid.reset_thumbnail_state();
        self.scanning.set(true);
        self.backend.rescan();
        self.update_status();
    }

    pub fn add_folder(&self) {
        let platform = self.platform;
        let owner = self.hwnd.get();
        let existing = self.roots.borrow().clone();
        thread::spawn(move || {
            if let Some(path) = platform.pick_folder(owner, &existing) {
                post(move |app| app.add_root(path));
            }
        });
    }

    fn add_root(&self, path: PathBuf) {
        {
            let mut roots = self.roots.borrow_mut();
            if !roots.contains(&path) {
                roots.push(path.clone());
            }
        }
        self.backend.set_roots(self.roots.borrow().clone());
        self.pending_scan.set(false);
        self.scanning.set(true);
        self.refresh_counts();
        self.update_status();
        self.select_folder(&path.to_string_lossy());
    }

    pub fn remove_folder(&self, path: &str) {
        {
            let mut roots = self.roots.borrow_mut();
            let Some(index) = roots.iter().position(|r| r.as_path() == std::path::Path::new(path)) else { return };
            roots.remove(index);
        }
        self.backend.set_roots(self.roots.borrow().clone());
        self.pending_scan.set(false);
        self.scanning.set(true);
        // Falls back to All if the selected folder was under this root.
        self.refresh_counts();
        self.update_status();
    }

    pub fn dismiss_error(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_error_text("".into());
        }
    }

    /// Recycle Bin move finished.
    pub fn after_delete(&self, item: MediaItem, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.backend.forget(item.path.clone());
                // Remove it right away instead of waiting for the library.
                let remaining: Vec<MediaItem> = self.all_items.borrow().iter().filter(|i| i.id != item.id).cloned().collect();
                *self.all_items.borrow_mut() = Arc::new(remaining);
                self.opened.borrow_mut().remove(item.id);
                self.refresh_counts();
                self.regroup(true);
                self.update_status();
            }
            Err(e) => self.show_error(format!("Couldn't move {} to the Recycle Bin: {e}", util::file_name(&item.path))),
        }
    }
}

/// Debug aid (`IG_FRAMETIMES=1`): print the gap between rendered frames to stderr.
fn install_frame_timer(ui: &AppWindow) {
    use slint::{ComponentHandle, RenderingState};
    let last = std::cell::Cell::new(None::<std::time::Instant>);
    let res = ui.window().set_rendering_notifier(move |state, _| {
        if let RenderingState::AfterRendering = state {
            let now = std::time::Instant::now();
            if let Some(prev) = last.replace(Some(now)) {
                eprintln!("frame_gap_ms {:.1}", (now - prev).as_secs_f64() * 1000.0);
            }
        }
    });
    if let Err(e) = res {
        eprintln!("IG_FRAMETIMES: rendering notifier unavailable: {e}");
    }
}

/// Connect the Slint callbacks to the app.
pub fn wire(ui: &AppWindow, vw: &ViewerWindow) {
    if std::env::var_os("IG_FRAMETIMES").is_some_and(|v| v == "1") {
        install_frame_timer(ui);
    }
    ui.on_nav_select(|id| with_app(|a| a.select_nav(id)));
    ui.on_nav_toggled(|c| with_app(|a| a.nav_toggled(c)));
    ui.on_add_folder(|| with_app(|a| a.add_folder()));
    ui.on_remove_folder(|p| with_app(|a| a.remove_folder(&p)));
    ui.on_select_folder(|p| with_app(|a| a.select_folder(&p)));
    ui.on_toggle_folder(|p| with_app(|a| a.toggle_folder(&p)));
    ui.on_sort_selected(|i| with_app(|a| a.set_sort(i)));
    ui.on_view_mode_selected(|i| with_app(|a| a.set_view_mode(i)));
    ui.on_video_launch_selected(|i| with_app(|a| a.set_video_launch(i)));
    ui.on_wheel_action_selected(|i| with_app(|a| a.set_wheel_action(i)));
    ui.on_tile_size_committed(|v| with_app(|a| a.commit_tile_size(v)));
    ui.on_columns_changed(|c, px| with_app(|a| a.columns_changed(c, px)));
    ui.on_rescan(|| with_app(|a| a.rescan()));
    ui.on_tile_activated(|f| with_app(|a| a.tile_activated(f)));
    ui.on_grid_nav(|code, page| with_app(|a| a.grid_nav(code, page)));
    ui.on_top_row_changed(|r| with_app(|a| a.top_row_changed(r)));
    ui.on_scrub_seek(|f| with_app(|a| a.scrub_seek(f)));
    ui.on_scrub_hover(|f| with_app(|a| a.scrub_hover(f)));
    ui.on_layout_metrics(|px, h| with_app(|a| a.layout_metrics(px, h)));
    ui.on_toggle_favorite_focused(|| with_app(|a| a.toggle_favorite_focused()));
    ui.on_slideshow_start(|| with_app(|a| a.slide_start(false)));
    ui.on_otd_open(|| with_app(|a| a.select_nav(NAV_ON_THIS_DAY)));
    ui.on_otd_dismiss(|| with_app(|a| a.dismiss_otd()));
    ui.on_dismiss_error(|| with_app(|a| a.dismiss_error()));
    ui.on_open_with_add(|| with_app(|a| a.open_with_add()));
    ui.on_open_with_remove(|| with_app(|a| a.open_with_remove()));
    ui.on_choose_default_apps(|| with_app(|a| a.choose_default_apps()));

    crate::viewer_window::wire_windows(ui, vw);
    vw.on_viewer_close(|| with_app(|a| a.viewer_back()));
    vw.on_viewer_step(|d| with_app(|a| a.viewer_step(d)));
    vw.on_viewer_jump(|end| with_app(|a| a.viewer_jump(end)));
    vw.on_viewer_reveal(|| with_app(|a| a.viewer_reveal()));
    vw.on_viewer_delete(|| with_app(|a| a.viewer_delete()));
    vw.on_viewer_play(|| with_app(|a| a.viewer_play()));
    vw.on_viewer_favorite_toggle(|| with_app(|a| a.viewer_favorite()));
    vw.on_viewer_set_background(|| with_app(|a| a.viewer_set_background()));
    vw.on_viewer_set_lock_screen(|| with_app(|a| a.viewer_set_lock_screen()));

    crate::viewer::wire_zoom(vw);
    crate::slideshow::wire(vw);

    let video = vw.global::<Video>();
    video.on_toggle_play(|| with_app(|a| a.video_toggle()));
    video.on_replay(|| with_app(|a| a.video_replay()));
    video.on_scrub(|f, done| with_app(|a| a.video_scrub(f, done)));
    video.on_seek_by(|ms| with_app(|a| a.video_seek_by(ms)));
    video.on_seek_fraction(|f| with_app(|a| a.video_seek_fraction(f)));
    video.on_set_volume(|v, done| with_app(|a| a.video_set_volume(v, done)));
    video.on_volume_step(|d| with_app(|a| a.video_volume_step(d)));
    video.on_toggle_mute(|| with_app(|a| a.video_toggle_mute()));
    video.on_toggle_loop(|| with_app(|a| a.video_toggle_loop()));
    video.on_toggle_loop_key(|| with_app(|a| a.video_toggle_loop_hint()));
    video.on_toggle_shuffle(|| with_app(|a| a.video_toggle_shuffle()));
    video.on_set_rate(|r| with_app(|a| a.video_set_rate(r)));
    video.on_rate_step(|d| with_app(|a| a.video_rate_step(d)));
    video.on_toggle_fullscreen(|| with_app(|a| a.toggle_fullscreen()));
    video.on_resized(|| with_app(|a| a.video_resized()));
}