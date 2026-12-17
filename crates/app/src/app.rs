//! Application state and the glue between library events and the UI.
//!
//! All of this lives on the UI thread. Worker threads hand results back with
//! [`post`], which hops onto the event loop and runs against the installed [`App`].

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

use gallery_core::library::LibraryEvent;
use gallery_core::{Filter, MediaItem, MediaKind, SortKey};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::backend::{keys, Backend, Platform, Startup};
use crate::grid::{GridModel, Nav, ThumbCache};
use crate::video::VideoCtl;
use crate::viewer::{DecodeWorker, ViewerState};
use crate::{util, AppWindow, FolderEntry, Video};

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

pub fn install(app: Rc<App>) {
    APP.with(|a| *a.borrow_mut() = Some(app));
}

/// Drop the app (stops the library and worker threads).
pub fn uninstall() {
    let app = APP.with(|a| a.borrow_mut().take());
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    All,
    Photos,
    Videos,
    Folder(usize),
}

/// Navigation ids shared with the Slint side.
pub const NAV_ALL: i32 = 0;
pub const NAV_PHOTOS: i32 = 1;
pub const NAV_VIDEOS: i32 = 2;
pub const NAV_FOLDER_BASE: i32 = 10;
pub const NAV_SETTINGS: i32 = 99;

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
    pub backend: Backend,
    pub platform: Platform,
    pub grid: Rc<GridModel>,
    pub thumbs: Rc<RefCell<ThumbCache>>,
    pub viewer: RefCell<ViewerState>,
    pub decoder: DecodeWorker,
    pub video: VideoCtl,
    all_items: RefCell<Arc<Vec<MediaItem>>>,
    roots: RefCell<Vec<PathBuf>>,
    view: Cell<View>,
    sort: Cell<SortKey>,
    columns: Cell<usize>,
    tile_px: Cell<f32>,
    top_row: Cell<usize>,
    scanning: Cell<bool>,
    got_items: Cell<bool>,
    hwnd: isize,
}

impl App {
    pub fn new(ui: &AppWindow, backend: Backend, dark: bool, hwnd: isize) -> Rc<App> {
        // ~2,000 thumbnails, and never more than 384 MiB of pixels.
        let thumbs = Rc::new(RefCell::new(ThumbCache::new(2000, 384 << 20)));
        let request = Box::new(|id: i64, path: &std::path::Path| with_app(|a| a.backend.request_thumbnail(id, path)));
        let grid = Rc::new(GridModel::new(thumbs.clone(), request));
        grid.set_dark(dark);
        ui.set_rows(ModelRc::from(grid.clone()));
        let platform = backend.platform();
        Rc::new(App {
            ui: ui.as_weak(),
            platform,
            decoder: DecodeWorker::new(platform),
            backend,
            grid,
            thumbs,
            viewer: RefCell::new(ViewerState::default()),
            video: VideoCtl::default(),
            all_items: RefCell::new(Arc::new(Vec::new())),
            roots: RefCell::new(Vec::new()),
            view: Cell::new(View::All),
            sort: Cell::new(SortKey::Taken),
            columns: Cell::new(1),
            tile_px: Cell::new(TILE_DEFAULT),
            top_row: Cell::new(0),
            scanning: Cell::new(true),
            got_items: Cell::new(false),
            hwnd,
        })
    }

    /// Apply settings read at startup.
    pub fn apply_startup(&self, startup: Startup) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = &startup.settings;
        let sort = match s.get(keys::SORT).map(String::as_str) {
            Some("modified") => SortKey::Modified,
            _ => SortKey::Taken,
        };
        self.sort.set(sort);
        ui.set_sort_index(if sort == SortKey::Modified { 1 } else { 0 });
        let tile = s
            .get(keys::TILE_SIZE)
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(TILE_DEFAULT)
            .clamp(TILE_MIN, TILE_MAX);
        ui.set_tile_size(tile);
        ui.set_nav_collapsed(matches!(s.get(keys::NAV_COLLAPSED).map(String::as_str), Some("1") | Some("true")));
        // The grid may have been laid out before the app was installed.
        let columns = ui.get_columns().max(1) as usize;
        self.columns.set(columns);
        self.grid.relayout(columns, &|s, c| self.backend.layout_rows(s, c));
        self.load_video_prefs(&startup.settings);
        *self.roots.borrow_mut() = startup.roots;
        self.scanning.set(true);
        self.refresh_counts();
        self.update_status();
        self.update_view_header();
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
                self.regroup(true);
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
                // The viewer shows the thumbnail while the full image loads.
                let show_in_viewer = {
                    let v = self.viewer.borrow();
                    v.open && v.id == id
                };
                if show_in_viewer {
                    if let Some(ui) = self.ui.upgrade() {
                        if ui.get_viewer_loading() {
                            ui.set_viewer_image(img);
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
        let st = if !self.got_items.get() {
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
        let folders: Vec<FolderEntry> = self
            .roots
            .borrow()
            .iter()
            .map(|r| FolderEntry {
                name: util::folder_name(r).into(),
                path: r.to_string_lossy().into_owned().into(),
                count: util::thousands(items.iter().filter(|i| i.path.starts_with(r)).count()).into(),
            })
            .collect();
        ui.set_folders(ModelRc::new(VecModel::from(folders)));
    }

    /// Rebuild sections and rows for the current view. With `keep_position`
    /// the scroll position, focus and viewer stay on the same items.
    fn regroup(&self, keep_position: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let all = self.all_items.borrow().clone();
        let (items, filter) = match self.view.get() {
            View::All => (all, Filter::All),
            View::Photos => (all, Filter::Photos),
            View::Videos => (all, Filter::Videos),
            View::Folder(i) => match self.roots.borrow().get(i) {
                Some(root) => (Arc::new(all.iter().filter(|it| it.path.starts_with(root)).cloned().collect()), Filter::All),
                None => (all, Filter::All),
            },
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
        let sections = self.backend.group_by_month(&items, self.sort.get(), filter);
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

        // Keep the viewer on its item; if it vanished, show its neighbour.
        let (open, id, flat) = {
            let v = self.viewer.borrow();
            (v.open, v.id, v.flat)
        };
        if open {
            match self.grid.flat_of_id(id) {
                Some(f) => {
                    self.viewer.borrow_mut().flat = f;
                    ui.set_viewer_position(format!("{} of {}", util::thousands(f + 1), util::thousands(n)).into());
                    ui.set_viewer_has_prev(f > 0);
                    ui.set_viewer_has_next(f + 1 < n);
                }
                None if n == 0 => self.close_viewer(),
                None => self.show_viewer_at(flat.min(n - 1)),
            }
        }
    }

    fn update_view_header(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let n = self.grid.len();
        let (title, noun) = match self.view.get() {
            View::All => ("All".to_string(), if n == 1 { "item" } else { "items" }),
            View::Photos => ("Photos".to_string(), if n == 1 { "photo" } else { "photos" }),
            View::Videos => ("Videos".to_string(), if n == 1 { "video" } else { "videos" }),
            View::Folder(i) => (
                self.roots.borrow().get(i).map(|r| util::folder_name(r)).unwrap_or_default(),
                if n == 1 { "item" } else { "items" },
            ),
        };
        ui.set_view_title(title.into());
        ui.set_view_subtitle(format!("{} {noun}", util::thousands(n)).into());
        ui.set_view_empty(n == 0);
        let empty_text = match self.view.get() {
            View::Photos => "No photos here yet",
            View::Videos => "No videos here yet",
            View::Folder(_) => "Nothing in this folder yet",
            View::All => "Nothing here yet",
        };
        ui.set_view_empty_text(empty_text.into());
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

    // -----------------------------------------------------------------------
    // UI callbacks

    pub fn select_nav(&self, id: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        // -1: back to the current gallery view (e.g. Esc in Settings).
        let id = if id < 0 {
            match self.view.get() {
                View::All => NAV_ALL,
                View::Photos => NAV_PHOTOS,
                View::Videos => NAV_VIDEOS,
                View::Folder(i) => NAV_FOLDER_BASE + i as i32,
            }
        } else {
            id
        };
        if id == NAV_SETTINGS {
            ui.set_selected_nav(id);
            ui.set_settings_open(true);
            return;
        }
        let view = match id {
            NAV_ALL => View::All,
            NAV_PHOTOS => View::Photos,
            NAV_VIDEOS => View::Videos,
            f if f >= NAV_FOLDER_BASE => {
                let i = (f - NAV_FOLDER_BASE) as usize;
                if i >= self.roots.borrow().len() {
                    return;
                }
                View::Folder(i)
            }
            _ => return,
        };
        ui.set_selected_nav(id);
        ui.set_settings_open(false);
        if self.viewer_is_open() {
            self.close_viewer();
        }
        if view != self.view.get() {
            self.view.set(view);
            ui.set_show_focus(false);
            ui.set_focused_flat(-1);
            self.backend.clear_pending_thumbnails();
            self.thumbs.borrow_mut().pending.clear();
            self.regroup(false);
        }
    }

    pub fn nav_toggled(&self, collapsed: bool) {
        self.backend.set_setting(keys::NAV_COLLAPSED, if collapsed { "1" } else { "0" });
    }

    pub fn set_sort(&self, index: i32) {
        let sort = if index == 1 { SortKey::Modified } else { SortKey::Taken };
        if sort == self.sort.get() {
            return;
        }
        self.sort.set(sort);
        self.backend.set_setting(keys::SORT, if sort == SortKey::Modified { "modified" } else { "taken" });
        self.backend.clear_pending_thumbnails();
        self.thumbs.borrow_mut().pending.clear();
        self.regroup(false);
    }

    pub fn commit_tile_size(&self, size: f32) {
        let size = size.clamp(TILE_MIN, TILE_MAX);
        self.backend.set_setting(keys::TILE_SIZE, &format!("{}", size.round()));
    }

    pub fn columns_changed(&self, columns: i32, tile_px: f32) {
        let columns = columns.max(1) as usize;
        if tile_px.is_finite() && tile_px > 0.0 {
            self.tile_px.set(tile_px);
        }
        if columns == self.columns.get() {
            return;
        }
        let anchor = (self.top_row.get() > 0).then(|| self.grid.first_flat_of_row(self.top_row.get())).flatten();
        self.columns.set(columns);
        self.grid.relayout(columns, &|s, c| self.backend.layout_rows(s, c));
        let Some(ui) = self.ui.upgrade() else { return };
        ui.invoke_reset_top();
        // Keep roughly the same photos at the top of the window.
        match anchor.and_then(|f| self.grid.row_of_flat(f)) {
            Some(row) => {
                self.top_row.set(row);
                let rows = self.grid.row_count().max(1);
                let (_, total) = self.grid.row_offset(row, self.tile_px.get());
                let avg = total / rows as f32;
                ui.invoke_set_scroll(-(row as f32 * avg));
                ui.invoke_ensure_row(row as i32);
            }
            None => self.top_row.set(0),
        }
        self.update_sticky();
    }

    pub fn top_row_changed(&self, row: i32) {
        let row = row.max(0) as usize;
        if row != self.top_row.get() {
            self.top_row.set(row);
            self.update_sticky();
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
                self.show_viewer_at(f);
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
            self.show_viewer_at(f);
        }
    }

    pub fn rescan(&self) {
        self.grid.reset_thumbnail_state();
        self.scanning.set(true);
        self.backend.rescan();
        self.update_status();
    }

    pub fn add_folder(&self) {
        let platform = self.platform;
        let owner = self.hwnd;
        let existing = self.roots.borrow().clone();
        thread::spawn(move || {
            if let Some(path) = platform.pick_folder(owner, &existing) {
                post(move |app| app.add_root(path));
            }
        });
    }

    fn add_root(&self, path: PathBuf) {
        let index = {
            let mut roots = self.roots.borrow_mut();
            match roots.iter().position(|r| *r == path) {
                Some(i) => i,
                None => {
                    roots.push(path);
                    roots.len() - 1
                }
            }
        };
        self.backend.set_roots(self.roots.borrow().clone());
        self.scanning.set(true);
        self.refresh_counts();
        self.update_status();
        self.select_nav(NAV_FOLDER_BASE + index as i32);
    }

    pub fn remove_folder(&self, index: i32) {
        let Ok(index) = usize::try_from(index) else { return };
        {
            let mut roots = self.roots.borrow_mut();
            if index >= roots.len() {
                return;
            }
            roots.remove(index);
        }
        self.backend.set_roots(self.roots.borrow().clone());
        self.scanning.set(true);
        if let View::Folder(i) = self.view.get() {
            if i == index {
                self.select_nav(NAV_ALL);
            } else if i > index {
                self.view.set(View::Folder(i - 1));
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_selected_nav(NAV_FOLDER_BASE + i as i32 - 1);
                }
            }
        }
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
                self.refresh_counts();
                self.regroup(true);
                self.update_status();
            }
            Err(e) => self.show_error(format!("Couldn't move {} to the Recycle Bin: {e}", util::file_name(&item.path))),
        }
    }
}

/// Connect the Slint callbacks to the app.
pub fn wire(ui: &AppWindow) {
    ui.on_nav_select(|id| with_app(|a| a.select_nav(id)));
    ui.on_nav_toggled(|c| with_app(|a| a.nav_toggled(c)));
    ui.on_add_folder(|| with_app(|a| a.add_folder()));
    ui.on_remove_folder(|i| with_app(|a| a.remove_folder(i)));
    ui.on_sort_selected(|i| with_app(|a| a.set_sort(i)));
    ui.on_tile_size_committed(|v| with_app(|a| a.commit_tile_size(v)));
    ui.on_columns_changed(|c, px| with_app(|a| a.columns_changed(c, px)));
    ui.on_rescan(|| with_app(|a| a.rescan()));
    ui.on_tile_activated(|f| with_app(|a| a.tile_activated(f)));
    ui.on_grid_nav(|code, page| with_app(|a| a.grid_nav(code, page)));
    ui.on_top_row_changed(|r| with_app(|a| a.top_row_changed(r)));
    ui.on_viewer_close(|| with_app(|a| a.close_viewer()));
    ui.on_viewer_step(|d| with_app(|a| a.viewer_step(d)));
    ui.on_viewer_jump(|end| with_app(|a| a.viewer_jump(end)));
    ui.on_viewer_reveal(|| with_app(|a| a.viewer_reveal()));
    ui.on_viewer_delete(|| with_app(|a| a.viewer_delete()));
    ui.on_viewer_play(|| with_app(|a| a.viewer_play()));
    ui.on_dismiss_error(|| with_app(|a| a.dismiss_error()));

    let video = ui.global::<Video>();
    video.on_toggle_play(|| with_app(|a| a.video_toggle()));
    video.on_replay(|| with_app(|a| a.video_replay()));
    video.on_scrub(|f, done| with_app(|a| a.video_scrub(f, done)));
    video.on_seek_by(|ms| with_app(|a| a.video_seek_by(ms)));
    video.on_seek_fraction(|f| with_app(|a| a.video_seek_fraction(f)));
    video.on_set_volume(|v, done| with_app(|a| a.video_set_volume(v, done)));
    video.on_volume_step(|d| with_app(|a| a.video_volume_step(d)));
    video.on_toggle_mute(|| with_app(|a| a.video_toggle_mute()));
    video.on_toggle_loop(|| with_app(|a| a.video_toggle_loop()));
    video.on_toggle_fullscreen(|| with_app(|a| a.toggle_fullscreen()));
    video.on_resized(|| with_app(|a| a.video_resized()));
}