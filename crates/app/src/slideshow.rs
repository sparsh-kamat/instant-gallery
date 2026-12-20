//! Full-screen slideshow. It drives the viewer: the order is a list of flat
//! positions of the current view, and each step calls `show_viewer_at`.
//!
//! Between two items the picture fades through black (the next one is decoded
//! ahead of time, and the fade-in waits until it is on screen, so there is no
//! flash and no spinner). Photos stay for the chosen interval; a video plays
//! to its end and then the slideshow moves on, whatever the shuffle and
//! repeat settings of the video controls say.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Timer, TimerMode};

use crate::app::{with_app, App};
use crate::backend::keys;
use crate::{Slide, Video};

/// Seconds a photo stays, as offered in the control bar.
pub const INTERVALS: [u32; 4] = [3, 5, 10, 20];
pub const DEFAULT_INTERVAL: u32 = 5;
/// Fade to black before the swap (the Slint fade lasts a little less).
const FADE_OUT: Duration = Duration::from_millis(230);
/// How often the swap checks whether the next picture is ready.
const READY_POLL: Duration = Duration::from_millis(40);
/// Longest wait for the next picture before showing it anyway.
const READY_MAX: Duration = Duration::from_millis(2500);
/// A video that can't play is skipped after this long.
const SKIP_FAILED: Duration = Duration::from_millis(2000);

/// The interval to use for a saved or requested value: one of [`INTERVALS`].
pub fn normalize_interval(secs: i64) -> u32 {
    INTERVALS.iter().copied().find(|&i| i as i64 == secs).unwrap_or(DEFAULT_INTERVAL)
}

fn splitmix(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// `0..n` in a random order (Fisher-Yates); the same seed gives the same order.
pub fn shuffled_order(n: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..n).collect();
    let mut state = seed;
    for i in (1..n).rev() {
        let j = (splitmix(&mut state) % (i as u64 + 1)) as usize;
        order.swap(i, j);
    }
    order
}

/// The slideshow order and the position in it. Unshuffled it is the view's
/// own order starting at `current`; shuffled it is a random order that
/// starts with `current`.
pub fn build_order(n: usize, current: usize, shuffle: bool, seed: u64) -> (Vec<usize>, usize) {
    let current = current.min(n.saturating_sub(1));
    if !shuffle || n < 2 {
        return ((0..n).collect(), current);
    }
    let mut order = shuffled_order(n, seed);
    if let Some(at) = order.iter().position(|&f| f == current) {
        order.swap(0, at);
    }
    (order, 0)
}

/// `pos` moved by `delta`, wrapping around the `len` items.
pub fn wrap_step(pos: usize, len: usize, delta: i32) -> usize {
    if len == 0 {
        return 0;
    }
    (pos as i64 + delta as i64).rem_euclid(len as i64) as usize
}

pub struct SlideCtl {
    active: Cell<bool>,
    paused: Cell<bool>,
    shuffle: Cell<bool>,
    interval: Cell<u32>,
    /// Started from the gallery: Esc goes back there.
    from_gallery: Cell<bool>,
    /// Full screen was already on when the slideshow started.
    prev_fullscreen: Cell<bool>,
    order: RefCell<Vec<usize>>,
    pos: Cell<usize>,
    /// A swap is under way (fade out, switch, fade in).
    busy: Cell<bool>,
    /// A step asked for while busy.
    pending: Cell<Option<i32>>,
    advance_timer: Timer,
    fade_timer: Timer,
    ready_timer: Timer,
    seed: Cell<u64>,
}

impl Default for SlideCtl {
    fn default() -> Self {
        SlideCtl {
            active: Cell::new(false),
            paused: Cell::new(false),
            shuffle: Cell::new(false),
            interval: Cell::new(DEFAULT_INTERVAL),
            from_gallery: Cell::new(false),
            prev_fullscreen: Cell::new(false),
            order: RefCell::new(Vec::new()),
            pos: Cell::new(0),
            busy: Cell::new(false),
            pending: Cell::new(None),
            advance_timer: Timer::default(),
            fade_timer: Timer::default(),
            ready_timer: Timer::default(),
            seed: Cell::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0x1234_5678_9ABC_DEF1),
            ),
        }
    }
}

impl App {
    pub fn slide_active(&self) -> bool {
        self.slide.active.get()
    }

    fn slide_seed(&self) -> u64 {
        let mut s = self.slide.seed.get();
        let v = splitmix(&mut s);
        self.slide.seed.set(s);
        v
    }

    /// Restore the interval and shuffle saved by an earlier session.
    pub fn load_slide_prefs(&self, settings: &HashMap<String, String>) {
        let interval = settings.get(keys::SLIDE_INTERVAL).and_then(|v| v.trim().parse::<i64>().ok()).map(normalize_interval).unwrap_or(DEFAULT_INTERVAL);
        self.slide.interval.set(interval);
        self.slide.shuffle.set(matches!(settings.get(keys::SLIDE_SHUFFLE).map(String::as_str), Some("1") | Some("true")));
        if let Some(ui) = self.vw.upgrade() {
            let s = ui.global::<Slide>();
            s.set_interval_s(interval as i32);
            s.set_shuffle(self.slide.shuffle.get());
        }
    }

    /// Start the slideshow: from the item in the viewer, or from the first
    /// item of the gallery view.
    pub fn slide_start(&self, from_viewer: bool) {
        let Some(ui) = self.vw.upgrade() else { return };
        let n = self.grid.len();
        if self.slide.active.get() || n == 0 {
            return;
        }
        let from_viewer = from_viewer && self.viewer_is_open();
        let start = if from_viewer { self.viewer.borrow().flat.min(n - 1) } else { 0 };
        let s = &self.slide;
        s.active.set(true);
        s.paused.set(false);
        s.busy.set(false);
        s.pending.set(None);
        s.from_gallery.set(!from_viewer);
        s.prev_fullscreen.set(ui.global::<Video>().get_fullscreen());
        let (order, pos) = build_order(n, start, s.shuffle.get(), self.slide_seed());
        *s.order.borrow_mut() = order;
        s.pos.set(pos);
        self.platform.keep_awake(true);
        // Dev aid for screenshots (window captures of a full-screen window are stale).
        if std::env::var_os("IG_SLIDE_WINDOWED").is_none() {
            self.set_fullscreen(true);
        }
        let g = ui.global::<Slide>();
        g.set_paused(false);
        g.set_veil(false);
        g.set_active(true);
        self.slide_show_pos(pos);
        self.slide_arm();
    }

    /// Leave the slideshow (Esc, the exit button).
    pub fn slide_stop(&self) {
        if !self.slide.active.get() {
            return;
        }
        let from_gallery = self.slide.from_gallery.get();
        let prev_fullscreen = self.slide.prev_fullscreen.get();
        self.slide_end();
        if from_gallery {
            self.close_viewer();
        } else {
            self.set_fullscreen(prev_fullscreen);
        }
    }

    /// Stop everything the slideshow runs; leaves the viewer and full screen alone.
    pub(crate) fn slide_end(&self) {
        let s = &self.slide;
        if !s.active.replace(false) {
            return;
        }
        s.advance_timer.stop();
        s.fade_timer.stop();
        s.ready_timer.stop();
        s.busy.set(false);
        s.pending.set(None);
        self.platform.keep_awake(false);
        if let Some(ui) = self.vw.upgrade() {
            let g = ui.global::<Slide>();
            g.set_active(false);
            g.set_paused(false);
            g.set_veil(false);
        }
        // The video keeps the repeat setting the user chose.
        self.video_apply_loop();
    }

    /// The app is closing.
    pub fn slide_shutdown(&self) {
        if self.slide.active.get() {
            self.slide_end();
        }
    }

    /// Show the item at `pos` of the order and arm the next step.
    fn slide_show_pos(&self, pos: usize) {
        let n = self.grid.len();
        if n == 0 {
            self.slide_stop();
            return;
        }
        // The view changed under the slideshow (a rescan): start the order anew.
        if self.slide.order.borrow().len() != n {
            let current = self.viewer.borrow().flat;
            let (order, p) = build_order(n, current, self.slide.shuffle.get(), self.slide_seed());
            *self.slide.order.borrow_mut() = order;
            self.slide.pos.set(p);
            return self.slide_show_pos(p);
        }
        let pos = pos.min(n - 1);
        self.slide.pos.set(pos);
        let flat = self.slide.order.borrow()[pos];
        self.show_viewer_at(flat);
        self.slide_preload();
    }

    /// Decode the next item ahead of time.
    fn slide_preload(&self) {
        let order = self.slide.order.borrow();
        if order.len() < 2 {
            return;
        }
        let next = order[wrap_step(self.slide.pos.get(), order.len(), 1)];
        drop(order);
        self.preload_flat(next);
    }

    /// Start the countdown for a photo; a video moves on when it ends.
    fn slide_arm(&self) {
        let s = &self.slide;
        let flat = self.viewer.borrow().flat;
        if self.grid.is_video_at(flat) {
            return;
        }
        s.advance_timer.stop();
        if s.paused.get() || !s.active.get() {
            return;
        }
        s.advance_timer.start(TimerMode::SingleShot, Duration::from_secs(s.interval.get() as u64), || {
            with_app(|a| a.slide_advance(1))
        });
    }

    /// Move `delta` items (wrapping around) with a fade through black.
    pub fn slide_advance(&self, delta: i32) {
        let s = &self.slide;
        if !s.active.get() || delta == 0 {
            return;
        }
        if s.busy.get() {
            s.pending.set(Some(delta));
            return;
        }
        let Some(ui) = self.vw.upgrade() else { return };
        s.busy.set(true);
        s.advance_timer.stop();
        ui.global::<Slide>().set_veil(true);
        s.fade_timer.start(TimerMode::SingleShot, FADE_OUT, move || with_app(|a| a.slide_swap(delta)));
    }

    /// Black screen: switch to the next item, then fade back in once it is shown.
    fn slide_swap(&self, delta: i32) {
        let s = &self.slide;
        if !s.active.get() {
            return;
        }
        let n = self.grid.len();
        let next = wrap_step(s.pos.get(), n.max(1), delta);
        self.slide_show_pos(next);
        let since = Instant::now();
        s.ready_timer.start(TimerMode::Repeated, READY_POLL, move || {
            with_app(|a| {
                let loading = a.vw.upgrade().is_some_and(|ui| ui.get_viewer_loading());
                if loading && since.elapsed() < READY_MAX {
                    return;
                }
                a.slide_reveal();
            })
        });
    }

    /// Fade the next picture in and run what was asked for meanwhile.
    fn slide_reveal(&self) {
        let s = &self.slide;
        s.ready_timer.stop();
        if let Some(ui) = self.vw.upgrade() {
            ui.global::<Slide>().set_veil(false);
        }
        s.busy.set(false);
        self.slide_arm();
        if let Some(delta) = s.pending.take() {
            self.slide_advance(delta);
        }
    }

    pub fn slide_toggle_pause(&self) {
        let s = &self.slide;
        if !s.active.get() {
            return;
        }
        let paused = !s.paused.get();
        s.paused.set(paused);
        if let Some(ui) = self.vw.upgrade() {
            ui.global::<Slide>().set_paused(paused);
        }
        let video = self.grid.is_video_at(self.viewer.borrow().flat);
        if paused {
            s.advance_timer.stop();
            if video {
                self.video_pause();
            }
        } else if video {
            self.video_resume();
        } else {
            self.slide_arm();
        }
    }

    pub fn slide_set_interval(&self, secs: i32) {
        let secs = normalize_interval(secs as i64);
        self.slide.interval.set(secs);
        self.backend.set_setting(keys::SLIDE_INTERVAL, &secs.to_string());
        if let Some(ui) = self.vw.upgrade() {
            ui.global::<Slide>().set_interval_s(secs as i32);
        }
        if !self.slide.busy.get() {
            self.slide_arm();
        }
    }

    pub fn slide_toggle_shuffle(&self) {
        let on = !self.slide.shuffle.get();
        self.slide.shuffle.set(on);
        self.backend.set_setting(keys::SLIDE_SHUFFLE, if on { "1" } else { "0" });
        if let Some(ui) = self.vw.upgrade() {
            ui.global::<Slide>().set_shuffle(on);
        }
        if self.slide.active.get() {
            // Keep the picture on screen and re-deal what follows it.
            let current = self.viewer.borrow().flat;
            let (order, pos) = build_order(self.grid.len(), current, on, self.slide_seed());
            *self.slide.order.borrow_mut() = order;
            self.slide.pos.set(pos);
            self.slide_preload();
        }
    }

    /// The video on screen reached its end.
    pub fn slide_video_ended(&self) {
        if self.slide.active.get() && !self.slide.paused.get() {
            self.slide_advance(1);
        }
    }

    /// The video on screen can't be played: skip it after a moment.
    pub fn slide_video_failed(&self) {
        let s = &self.slide;
        if !s.active.get() || s.paused.get() {
            return;
        }
        s.advance_timer.start(TimerMode::SingleShot, SKIP_FAILED, || with_app(|a| a.slide_advance(1)));
    }
}

pub fn wire(ui: &crate::ViewerWindow) {
    let g = ui.global::<Slide>();
    g.on_start(|from_viewer| with_app(|a| a.slide_start(from_viewer)));
    g.on_exit(|| with_app(|a| a.slide_stop()));
    g.on_toggle_pause(|| with_app(|a| a.slide_toggle_pause()));
    g.on_prev(|| with_app(|a| a.slide_advance(-1)));
    g.on_next(|| with_app(|a| a.slide_advance(1)));
    g.on_set_interval(|s| with_app(|a| a.slide_set_interval(s)));
    g.on_toggle_shuffle(|| with_app(|a| a.slide_toggle_shuffle()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_is_a_permutation_and_repeatable() {
        for n in [0usize, 1, 2, 7, 100] {
            let a = shuffled_order(n, 42);
            let mut sorted = a.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..n).collect::<Vec<_>>());
            assert_eq!(a, shuffled_order(n, 42));
        }
        assert_ne!(shuffled_order(50, 1), shuffled_order(50, 2));
        assert_ne!(shuffled_order(50, 1), (0..50).collect::<Vec<_>>());
    }

    #[test]
    fn shuffle_reaches_every_position() {
        // Item 0 can land anywhere over many seeds.
        let mut seen = [false; 5];
        for seed in 0..200u64 {
            let at = shuffled_order(5, seed).iter().position(|&f| f == 0).unwrap();
            seen[at] = true;
        }
        assert!(seen.iter().all(|&s| s));
    }

    #[test]
    fn order_starts_at_the_current_item() {
        let (order, pos) = build_order(6, 3, false, 9);
        assert_eq!((order, pos), (vec![0, 1, 2, 3, 4, 5], 3));
        let (order, pos) = build_order(6, 3, true, 9);
        assert_eq!(pos, 0);
        assert_eq!(order[0], 3);
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(build_order(0, 0, true, 1), (vec![], 0));
        assert_eq!(build_order(1, 5, true, 1), (vec![0], 0));
    }

    #[test]
    fn stepping_wraps_around() {
        assert_eq!(wrap_step(4, 5, 1), 0);
        assert_eq!(wrap_step(0, 5, -1), 4);
        assert_eq!(wrap_step(2, 5, 1), 3);
        assert_eq!(wrap_step(0, 0, 1), 0);
    }

    #[test]
    fn intervals_are_limited_to_the_offered_ones() {
        assert_eq!(normalize_interval(3), 3);
        assert_eq!(normalize_interval(20), 20);
        assert_eq!(normalize_interval(7), DEFAULT_INTERVAL);
        assert_eq!(normalize_interval(-1), DEFAULT_INTERVAL);
    }
}
