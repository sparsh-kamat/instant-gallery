//! Full-window viewer: shows the thumbnail at once, swaps in a full-quality
//! decode from a background worker, and preloads the neighbours. Videos play
//! in place (see `video.rs`); their decoded frame is the poster.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use gallery_core::{MediaItem, MediaKind, SortKey};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::app::{post, with_app, App};
use crate::backend::Platform;
use crate::util;
use crate::{ViewerWindow, Zoom};

/// Longest side of the full-resolution decode used when zooming (keeps one
/// picture within what every GPU takes as a texture).
const MAX_DETAIL: u32 = 8192;

/// How many decoded full images to keep around (current + neighbours).
const FULL_CACHE: usize = 6;

#[derive(Default)]
pub struct ViewerState {
    pub open: bool,
    pub flat: usize,
    pub id: i64,
    full: HashMap<i64, Image>,
    full_order: VecDeque<i64>,
    inflight: HashSet<i64>,
    /// The picture the zoom asked a full-resolution decode for.
    detail_asked: Option<i64>,
    /// That decode, once it arrived (only for the item on screen).
    detail: Option<(i64, Image)>,
    /// True size of the item on screen, as the metadata reports it.
    pub dims: Option<(u32, u32)>,
}

impl ViewerState {
    fn remember(&mut self, id: i64, image: Image) {
        if self.full.insert(id, image).is_none() {
            self.full_order.push_back(id);
        }
        // Evict the oldest, but never what is on screen.
        while self.full_order.len() > FULL_CACHE {
            let Some(pos) = self.full_order.iter().position(|&x| x != self.id) else { break };
            if let Some(old) = self.full_order.remove(pos) {
                self.full.remove(&old);
            }
        }
    }

    /// The full-size still of `id` (a video's poster frame), if decoded.
    pub fn poster(&self, id: i64) -> Option<Image> {
        self.full.get(&id).cloned()
    }

    fn clear(&mut self) {
        self.detail_asked = None;
        self.detail = None;
        self.full.clear();
        self.full_order.clear();
        self.inflight.clear();
    }
}

pub struct DecodeJob {
    pub id: i64,
    pub path: PathBuf,
    pub video: bool,
    /// A zoom request: the full-resolution picture of the item on screen.
    pub detail: bool,
    pub width: u32,
    pub height: u32,
}

struct Queue {
    jobs: VecDeque<DecodeJob>,
    stop: bool,
}

/// One background thread that decodes viewer images. A new submission
/// replaces whatever is still queued, so holding an arrow key never builds up
/// a backlog.
pub struct DecodeWorker {
    shared: Arc<(Mutex<Queue>, Condvar)>,
}

impl DecodeWorker {
    pub fn new(platform: Platform) -> DecodeWorker {
        let shared = Arc::new((Mutex::new(Queue { jobs: VecDeque::new(), stop: false }), Condvar::new()));
        let worker = shared.clone();
        let spawned = thread::Builder::new().name("viewer-decode".into()).spawn(move || loop {
            let job = {
                let (lock, cv) = &*worker;
                let Ok(mut q) = lock.lock() else { return };
                loop {
                    if q.stop {
                        return;
                    }
                    if let Some(job) = q.jobs.pop_front() {
                        break job;
                    }
                    q = match cv.wait(q) {
                        Ok(q) => q,
                        Err(_) => return,
                    };
                }
            };
            let result = if job.video {
                platform.video_frame(job.id, &job.path, job.width.max(job.height).min(1280))
            } else {
                platform.decode(job.id, &job.path, job.width, job.height)
            };
            let buffer = result
                .and_then(|rgba| util::to_pixel_buffer(&rgba))
                .map_err(|e| format!("{e:#}"));
            let id = job.id;
            let detail = job.detail;
            post(move |app| app.on_decoded(id, detail, buffer));
        });
        if let Err(e) = spawned {
            log::error!("could not start the viewer decoder: {e}");
        }
        DecodeWorker { shared }
    }

    /// Run `job` next without dropping what is queued.
    pub fn submit_first(&self, job: DecodeJob) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.jobs.push_front(job);
            cv.notify_one();
        }
    }

    /// Queue `jobs` behind the ones already waiting.
    pub fn submit_append(&self, jobs: Vec<DecodeJob>) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.jobs.extend(jobs);
            cv.notify_one();
        }
    }

    pub fn submit(&self, jobs: Vec<DecodeJob>) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.jobs = jobs.into();
            cv.notify_one();
        }
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        if let Ok(mut q) = lock.lock() {
            q.stop = true;
            q.jobs.clear();
        }
        cv.notify_all();
    }
}

fn details(item: &MediaItem) -> String {
    let mut parts = Vec::new();
    if let (Some(w), Some(h)) = (item.meta.width, item.meta.height) {
        parts.push(format!("{w} \u{00D7} {h}"));
    }
    if let Some(ms) = item.meta.duration_ms {
        parts.push(util::duration(ms));
    }
    parts.push(util::file_size(item.size));
    parts.join("  \u{00B7}  ")
}

impl App {
    pub fn viewer_is_open(&self) -> bool {
        self.viewer.borrow().open
    }

    /// Open (or move) the viewer to a flat position of the current view.
    pub fn show_viewer_at(&self, flat: usize) {
        let Some(item) = self.grid.item_at(flat) else { return };
        let vw = &self.viewer_win;
        let n = self.grid.len();
        let video = item.kind == MediaKind::Video;

        vw.set_viewer_title(util::file_name(&item.path).into());
        vw.set_viewer_subtitle(util::long_date(item.sort_time(SortKey::Taken)).into());
        vw.set_viewer_details(details(&item).into());
        vw.set_viewer_position(format!("{} of {}", util::thousands(flat + 1), util::thousands(n)).into());
        vw.set_viewer_is_video(video);
        vw.set_viewer_duration(item.meta.duration_ms.map(util::duration).unwrap_or_default().into());
        vw.set_viewer_has_prev(flat > 0);
        vw.set_viewer_has_next(flat + 1 < n || (video && self.shuffle_on()));
        vw.set_viewer_error("".into());
        vw.set_viewer_favorite(item.favorite);
        vw.set_viewer_can_favorite(item.id > 0);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_focused_flat(flat as i32);
        }

        let (full, new_item) = {
            let mut v = self.viewer.borrow_mut();
            let new_item = !v.open || v.id != item.id;
            v.open = true;
            v.flat = flat;
            v.id = item.id;
            v.dims = item.meta.width.zip(item.meta.height);
            if new_item {
                v.detail_asked = None;
                v.detail = None;
            }
            let img = v.detail.as_ref().filter(|(id, _)| *id == item.id).map(|(_, i)| i.clone());
            (img.or_else(|| v.full.get(&item.id).cloned()), new_item)
        };
        {
            // Zoom starts at fit for every new item.
            let z = vw.global::<Zoom>();
            let (fw, fh) = item.meta.width.zip(item.meta.height).unwrap_or((0, 0));
            // A video reports its own size once it is loaded.
            z.set_full_w(if video { 0 } else { fw as i32 });
            z.set_full_h(if video { 0 } else { fh as i32 });
            if new_item {
                z.set_reset_token(z.get_reset_token().wrapping_add(1));
            }
        }
        match full {
            Some(img) => {
                vw.set_viewer_image(img);
                vw.set_viewer_loading(false);
            }
            None => {
                vw.set_viewer_image(self.thumbs.borrow().peek(item.id).unwrap_or_default());
                vw.set_viewer_loading(true);
            }
        }
        vw.set_viewer_open(true);
        // Own window: shown (or raised) first, so its size and scale are known.
        self.present_viewer();
        vw.global::<Zoom>().set_dpi(vw.window().scale_factor());

        self.queue_decodes(flat, &item, false);

        // Videos play in the viewer; stepping away drops the old player.
        if video {
            self.start_video(&item);
        } else {
            self.stop_video();
        }
    }

    /// Queue the decodes for the item at `flat` and its likely next steps,
    /// current first. Skips what is cached or already on its way. With
    /// `append` the jobs go behind whatever is queued instead of replacing it.
    pub fn queue_decodes(&self, flat: usize, item: &MediaItem, append: bool) {
        let size = self.viewer_win.window().size();
        let (w, h) = (size.width.max(640), size.height.max(480));
        let mut jobs = Vec::new();
        {
            let mut v = self.viewer.borrow_mut();
            for f in [Some(flat), flat.checked_add(1), flat.checked_sub(1), flat.checked_add(2)].into_iter().flatten() {
                let Some(it) = (if f == flat { Some(item.clone()) } else { self.grid.item_at(f) }) else { continue };
                if v.full.contains_key(&it.id) || v.inflight.contains(&it.id) {
                    continue;
                }
                v.inflight.insert(it.id);
                jobs.push(DecodeJob { id: it.id, path: it.path.clone(), video: it.kind == MediaKind::Video, detail: false, width: w, height: h });
            }
            // Anything not queued anymore will not arrive; let it be re-queued later.
            if !append {
                let queued: HashSet<i64> = jobs.iter().map(|j| j.id).collect();
                v.inflight.retain(|id| queued.contains(id) || *id == item.id);
            }
        }
        if !jobs.is_empty() {
            if append {
                self.decoder.submit_append(jobs);
            } else {
                self.decoder.submit(jobs);
            }
        }
    }

    /// Decode the item at `flat` ahead of time (the slideshow's next picture).
    pub fn preload_flat(&self, flat: usize) {
        let Some(it) = self.grid.item_at(flat) else { return };
        let size = self.viewer_win.window().size();
        let job = {
            let mut v = self.viewer.borrow_mut();
            if v.full.contains_key(&it.id) || v.inflight.contains(&it.id) {
                return;
            }
            v.inflight.insert(it.id);
            DecodeJob { id: it.id, path: it.path.clone(), video: it.kind == MediaKind::Video, detail: false, width: size.width.max(640), height: size.height.max(480) }
        };
        self.decoder.submit_append(vec![job]);
    }

    pub fn viewer_step(&self, delta: i32) {
        if self.slide_active() {
            self.slide_advance(delta.signum());
            return;
        }
        let (open, flat) = {
            let v = self.viewer.borrow();
            (v.open, v.flat)
        };
        if !open {
            return;
        }
        // Shuffle: Next on a video goes to a random other video.
        if delta > 0 && self.shuffle_on() && self.grid.is_video_at(flat) {
            self.shuffle_next();
            return;
        }
        let n = self.grid.len();
        let target = (flat as i64 + delta as i64).clamp(0, n.saturating_sub(1) as i64) as usize;
        if target != flat {
            self.show_viewer_at(target);
        }
    }

    /// Show or hide the Next arrow after shuffle was switched.
    pub fn refresh_has_next(&self) {
        let (open, flat) = {
            let v = self.viewer.borrow();
            (v.open, v.flat)
        };
        if let (true, Some(ui)) = (open, self.vw.upgrade()) {
            ui.set_viewer_has_next(flat + 1 < self.grid.len() || (self.grid.is_video_at(flat) && self.shuffle_on()));
        }
    }

    pub fn viewer_jump(&self, to_end: bool) {
        let n = self.grid.len();
        if n > 0 && self.viewer_is_open() {
            self.show_viewer_at(if to_end { n - 1 } else { 0 });
        }
    }

    /// Close the viewer window: stop playback, free the full-size images and
    /// put the keyboard on the gallery, on the tile of the last item viewed.
    /// Safe to call when the viewer is already closed.
    pub fn close_viewer(&self) {
        // Remember the window first: full screen is left right after.
        self.save_viewer_geometry();
        self.slide_end();
        self.stop_video();
        self.set_fullscreen(false);
        let flat = {
            let mut v = self.viewer.borrow_mut();
            v.open = false;
            v.clear();
            v.flat
        };
        if let Some(vw) = self.vw.upgrade() {
            vw.set_viewer_open(false);
            vw.set_viewer_image(Image::default());
            vw.set_viewer_loading(false);
            vw.set_viewer_error("".into());
            vw.global::<Zoom>().set_full_w(0);
            vw.global::<Zoom>().set_full_h(0);
            // Hidden in its normal state, so the next show places it from scratch.
            vw.window().set_maximized(false);
            if let Err(e) = vw.hide() {
                log::warn!("could not hide the viewer window: {e}");
            }
        }
        // Favorites removed while the viewer was open leave the view now.
        let removed = self.favs_dirty.get();
        if removed {
            self.regroup(true);
        }
        if let Some(ui) = self.ui.upgrade() {
            let flat = if removed { ui.get_focused_flat().max(0) as usize } else { flat };
            ui.set_focused_flat(flat as i32);
            if let Some(row) = self.grid.row_of_flat(flat) {
                ui.invoke_ensure_row(row as i32);
            }
            if ui.window().is_visible() {
                gallery_win::bring_to_front(crate::hwnd_of(&ui));
                ui.invoke_focus_keys();
            }
        }
    }

    pub fn on_decoded(&self, id: i64, detail: bool, result: Result<SharedPixelBuffer<Rgba8Pixel>, String>) {
        let current = {
            let mut v = self.viewer.borrow_mut();
            if !detail {
                v.inflight.remove(&id);
            }
            if !v.open {
                return;
            }
            v.id == id
        };
        let Some(ui) = self.vw.upgrade() else { return };
        if detail {
            // Only the zoomed item is interesting; a failure keeps the fitted picture.
            match result {
                Ok(buffer) if current => {
                    log::debug!("viewer: full-resolution image {}x{} arrived for {id}", buffer.width(), buffer.height());
                    let img = Image::from_rgba8(buffer);
                    self.viewer.borrow_mut().detail = Some((id, img.clone()));
                    ui.set_viewer_image(img);
                }
                Ok(_) => {}
                Err(e) => log::warn!("full-resolution decode failed for {id}: {e}"),
            }
            return;
        }
        match result {
            Ok(buffer) => {
                let img = Image::from_rgba8(buffer);
                self.viewer.borrow_mut().remember(id, img.clone());
                // A video's poster never replaces live frames.
                let has_detail = self.viewer.borrow().detail.as_ref().is_some_and(|(d, _)| *d == id);
                if current && !has_detail && !self.video_showing_frames(id) {
                    ui.set_viewer_image(img);
                    ui.set_viewer_loading(false);
                }
            }
            Err(e) => {
                log::warn!("viewer decode failed for {id}: {e}");
                if current {
                    ui.set_viewer_loading(false);
                    ui.set_viewer_error("Instant Gallery couldn't open this file. It may be damaged or in a format Windows can't read.".into());
                }
            }
        }
    }

    /// The zoom went past the loaded resolution: decode the picture at (up
    /// to) its real size, once per item. The fitted picture stays on screen
    /// until it is ready.
    pub fn viewer_need_detail(&self) {
        let Some(item) = self.current_item() else { return };
        if item.kind == MediaKind::Video {
            self.video_need_detail();
            return;
        }
        let (fw, fh) = {
            let mut v = self.viewer.borrow_mut();
            if v.detail_asked == Some(item.id) {
                return;
            }
            v.detail_asked = Some(item.id);
            v.dims.unwrap_or((MAX_DETAIL, MAX_DETAIL))
        };
        let side = fw.max(fh).max(1);
        let k = (MAX_DETAIL as f64 / side as f64).min(1.0);
        let (w, h) = (((fw as f64 * k).round() as u32).max(1), ((fh as f64 * k).round() as u32).max(1));
        log::debug!("viewer: full-resolution decode requested for {} at {w}x{h}", item.id);
        self.decoder.submit_first(DecodeJob { id: item.id, path: item.path.clone(), video: false, detail: true, width: w, height: h });
    }

    pub(crate) fn current_item(&self) -> Option<MediaItem> {
        let v = self.viewer.borrow();
        if !v.open {
            return None;
        }
        self.grid.item_at(v.flat).filter(|it| it.id == v.id)
    }

    /// "Open with default app" (also the fallback when in-app playback fails).
    pub fn viewer_play(&self) {
        let Some(item) = self.current_item() else { return };
        self.video_pause();
        let platform = self.platform;
        thread::spawn(move || {
            if let Err(e) = platform.open_with_default(&item.path) {
                let msg = format!("Couldn't open {}: {e:#}", util::file_name(&item.path));
                post(move |app| app.show_error(msg));
            }
        });
    }

    pub fn viewer_reveal(&self) {
        let Some(item) = self.current_item() else { return };
        let platform = self.platform;
        thread::spawn(move || {
            if let Err(e) = platform.reveal(&item.path) {
                let msg = format!("Couldn't show {} in File Explorer: {e:#}", util::file_name(&item.path));
                post(move |app| app.show_error(msg));
            }
        });
    }

    /// The user confirmed the delete flyout.
    pub fn viewer_delete(&self) {
        let Some(item) = self.current_item() else { return };
        // The player holds the file open; let go of it before recycling.
        self.stop_video_of(item.id);
        let platform = self.platform;
        thread::spawn(move || {
            let result = platform.recycle(&item.path).map_err(|e| format!("{e:#}"));
            post(move |app| app.after_delete(item, result));
        });
    }
}

/// Hook the zoom's request for more detail up to the app.
pub fn wire_zoom(ui: &ViewerWindow) {
    ui.global::<Zoom>().on_need_detail(|| with_app(|a| a.viewer_need_detail()));
}
