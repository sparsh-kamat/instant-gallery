//! Full-window viewer: shows the thumbnail at once, swaps in a full-quality
//! decode from a background worker, and preloads the neighbours. Videos play
//! in place (see `video.rs`); their decoded frame is the poster.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use gallery_core::{MediaItem, MediaKind, SortKey};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::app::{post, App};
use crate::backend::Platform;
use crate::util;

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
        self.full.clear();
        self.full_order.clear();
        self.inflight.clear();
    }
}

pub struct DecodeJob {
    pub id: i64,
    pub path: PathBuf,
    pub video: bool,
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
            post(move |app| app.on_decoded(id, buffer));
        });
        if let Err(e) = spawned {
            log::error!("could not start the viewer decoder: {e}");
        }
        DecodeWorker { shared }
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
        let Some(ui) = self.ui.upgrade() else { return };
        let Some(item) = self.grid.item_at(flat) else { return };
        let n = self.grid.len();
        let video = item.kind == MediaKind::Video;

        ui.set_viewer_title(util::file_name(&item.path).into());
        ui.set_viewer_subtitle(util::long_date(item.sort_time(SortKey::Taken)).into());
        ui.set_viewer_details(details(&item).into());
        ui.set_viewer_position(format!("{} of {}", util::thousands(flat + 1), util::thousands(n)).into());
        ui.set_viewer_is_video(video);
        ui.set_viewer_duration(item.meta.duration_ms.map(util::duration).unwrap_or_default().into());
        ui.set_viewer_has_prev(flat > 0);
        ui.set_viewer_has_next(flat + 1 < n);
        ui.set_viewer_error("".into());
        ui.set_focused_flat(flat as i32);

        let full = {
            let mut v = self.viewer.borrow_mut();
            v.open = true;
            v.flat = flat;
            v.id = item.id;
            v.full.get(&item.id).cloned()
        };
        match full {
            Some(img) => {
                ui.set_viewer_image(img);
                ui.set_viewer_loading(false);
            }
            None => {
                ui.set_viewer_image(self.thumbs.borrow().peek(item.id).unwrap_or_default());
                ui.set_viewer_loading(true);
            }
        }
        ui.set_viewer_open(true);

        // Current first, then the likely next steps.
        let size = ui.window().size();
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
                jobs.push(DecodeJob { id: it.id, path: it.path.clone(), video: it.kind == MediaKind::Video, width: w, height: h });
            }
            // Anything not queued anymore will not arrive; let it be re-queued later.
            let queued: HashSet<i64> = jobs.iter().map(|j| j.id).collect();
            v.inflight.retain(|id| queued.contains(id) || *id == item.id);
        }
        if !jobs.is_empty() {
            self.decoder.submit(jobs);
        }

        // Videos play in the viewer; stepping away drops the old player.
        if video {
            self.start_video(&item);
        } else {
            self.stop_video();
        }
    }

    pub fn viewer_step(&self, delta: i32) {
        let (open, flat) = {
            let v = self.viewer.borrow();
            (v.open, v.flat)
        };
        if !open {
            return;
        }
        let n = self.grid.len();
        let target = (flat as i64 + delta as i64).clamp(0, n.saturating_sub(1) as i64) as usize;
        if target != flat {
            self.show_viewer_at(target);
        }
    }

    pub fn viewer_jump(&self, to_end: bool) {
        let n = self.grid.len();
        if n > 0 && self.viewer_is_open() {
            self.show_viewer_at(if to_end { n - 1 } else { 0 });
        }
    }

    pub fn close_viewer(&self) {
        self.stop_video();
        self.set_fullscreen(false);
        let flat = {
            let mut v = self.viewer.borrow_mut();
            v.open = false;
            v.clear();
            v.flat
        };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_viewer_open(false);
            ui.set_focused_flat(flat as i32);
            if let Some(row) = self.grid.row_of_flat(flat) {
                ui.invoke_ensure_row(row as i32);
            }
        }
    }

    pub fn on_decoded(&self, id: i64, result: Result<SharedPixelBuffer<Rgba8Pixel>, String>) {
        let current = {
            let mut v = self.viewer.borrow_mut();
            v.inflight.remove(&id);
            if !v.open {
                return;
            }
            v.id == id
        };
        let Some(ui) = self.ui.upgrade() else { return };
        match result {
            Ok(buffer) => {
                let img = Image::from_rgba8(buffer);
                self.viewer.borrow_mut().remember(id, img.clone());
                // A video's poster never replaces live frames.
                if current && !self.video_showing_frames(id) {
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

    fn current_item(&self) -> Option<MediaItem> {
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
