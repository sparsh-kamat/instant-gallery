//! In-app video playback in the viewer. Owns the player of the video on
//! screen, turns its frames into the viewer image and keeps the `Video`
//! global (the controls) in sync. Everything here runs on the UI thread;
//! player callbacks hop over with [`post`] and carry a generation number so
//! late events from a player that was already dropped are ignored.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gallery_core::{MediaItem, MediaKind};
use gallery_win::PlayerEvent;
use slint::{ComponentHandle, Image, Timer, TimerMode};

use crate::app::{post, with_app, App};
use crate::backend::{keys, Player};
use crate::{util, Video, Zoom};

/// Scrubbing seeks at most this often (the final seek on release always goes out).
const SEEK_INTERVAL: Duration = Duration::from_millis(100);
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
/// Position reports this soon after a seek may still describe the old position.
const SEEK_SETTLE: Duration = Duration::from_millis(350);
/// How long the on-screen hint ("Speed 1.5×") stays.
const HINT_FOR: Duration = Duration::from_millis(1300);
/// Playback speeds, slowest first.
pub const RATES: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];
/// Longest side of the frames asked for while a video is zoomed in.
const ZOOM_OUTPUT: u32 = 2560;

/// The speed one step up (`dir > 0`) or down from `current`, stopping at the ends.
pub fn step_rate(current: f32, dir: i32) -> f32 {
    let i = RATES.iter().position(|r| (r - current).abs() < 0.001).unwrap_or(3) as i32;
    RATES[(i + dir.signum()).clamp(0, RATES.len() as i32 - 1) as usize]
}

/// "1×", "1.5×", "0.25×".
pub fn rate_label(rate: f32) -> String {
    format!("{rate}\u{00D7}")
}

/// A random video among the `n` items other than `current`: `r` is a random
/// number, `is_video(i)` tells which items are videos. `None` when there is no
/// other video.
pub fn pick_random_video(n: usize, current: usize, is_video: impl Fn(usize) -> bool, r: u64) -> Option<usize> {
    let candidates = || (0..n).filter(|&i| i != current && is_video(i));
    let count = candidates().count();
    if count == 0 {
        return None;
    }
    candidates().nth((r % count as u64) as usize)
}

struct Session {
    gen: u64,
    id: i64,
    player: Player,
    /// 0 while unknown.
    duration_ms: u64,
    position_ms: u64,
    playing: bool,
    ended: bool,
    got_frame: bool,
    scrubbing: bool,
    last_seek: Option<Instant>,
    pending_seek: Option<u64>,
    output: (u32, u32),
    /// The video's own frame size, once loaded.
    natural: (u32, u32),
}

impl Session {
    fn clamp(&self, ms: u64) -> u64 {
        if self.duration_ms > 0 {
            ms.min(self.duration_ms)
        } else {
            ms
        }
    }
}

/// Playback state owned by the app.
pub struct VideoCtl {
    session: RefCell<Option<Session>>,
    gen: Cell<u64>,
    volume: Cell<f32>,
    muted: Cell<bool>,
    looping: Cell<bool>,
    shuffle: Cell<bool>,
    /// Playback speed; kept while moving between videos, not saved.
    rate: Cell<f32>,
    rng: Cell<u64>,
    hint_timer: Timer,
    resize_timer: Timer,
    seek_timer: Timer,
    /// Dev aid (`IG_OPEN_VIDEO=1`): open the first video once items arrive.
    open_first_pending: Cell<bool>,
}

impl Default for VideoCtl {
    fn default() -> Self {
        VideoCtl {
            session: RefCell::new(None),
            gen: Cell::new(0),
            volume: Cell::new(1.0),
            muted: Cell::new(false),
            looping: Cell::new(false),
            shuffle: Cell::new(false),
            rate: Cell::new(1.0),
            rng: Cell::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0x9E37_79B9_7F4A_7C15)
                    | 1,
            ),
            hint_timer: Timer::default(),
            resize_timer: Timer::default(),
            seek_timer: Timer::default(),
            open_first_pending: Cell::new(false),
        }
    }
}

fn ms_i32(ms: u64) -> i32 {
    ms.min(i32::MAX as u64) as i32
}

impl App {
    fn with_session<R>(&self, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        self.video.session.borrow_mut().as_mut().map(f)
    }

    /// Restore volume / mute / loop saved by an earlier session.
    pub fn load_video_prefs(&self, settings: &HashMap<String, String>) {
        let volume = settings
            .get(keys::VOLUME)
            .and_then(|s| s.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(1.0);
        let flag = |k: &str| matches!(settings.get(k).map(String::as_str), Some("1") | Some("true"));
        self.video.volume.set(volume);
        self.video.muted.set(flag(keys::MUTED));
        self.video.looping.set(flag(keys::LOOP));
        self.video.shuffle.set(flag(keys::SHUFFLE));
        self.video.open_first_pending.set(std::env::var("IG_OPEN_VIDEO").is_ok_and(|v| v == "1"));
        self.sync_video_prefs();
    }

    fn sync_video_prefs(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let v = ui.global::<Video>();
        v.set_volume(self.video.volume.get());
        v.set_muted(self.video.muted.get());
        v.set_looping(self.video.looping.get());
        v.set_shuffle(self.video.shuffle.get());
        v.set_rate(self.video.rate.get());
    }

    fn next_random(&self) -> u64 {
        // xorshift64*
        let mut x = self.video.rng.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.video.rng.set(x);
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Show `text` over the video for a moment.
    pub fn show_hint(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<Video>().set_hint(text.into());
        self.video.hint_timer.start(TimerMode::SingleShot, HINT_FOR, || {
            with_app(|a| {
                if let Some(ui) = a.ui.upgrade() {
                    ui.global::<Video>().set_hint("".into());
                }
            })
        });
    }

    fn persist_video_prefs(&self) {
        self.backend.set_setting(keys::VOLUME, &format!("{:.2}", self.video.volume.get()));
        self.backend.set_setting(keys::MUTED, if self.video.muted.get() { "1" } else { "0" });
        self.backend.set_setting(keys::LOOP, if self.video.looping.get() { "1" } else { "0" });
        self.backend.set_setting(keys::SHUFFLE, if self.video.shuffle.get() { "1" } else { "0" });
    }

    /// The viewer covers the whole window: its size in physical pixels.
    fn video_output_size(&self) -> (u32, u32) {
        match self.ui.upgrade() {
            Some(ui) => {
                let s = ui.window().size();
                (s.width.max(16), s.height.max(16))
            }
            None => (1280, 720),
        }
    }

    /// Start playing `item` in the viewer (autoplay). The viewer keeps
    /// showing the poster until the first frame arrives.
    pub fn start_video(&self, item: &MediaItem) {
        self.stop_video();
        let Some(ui) = self.ui.upgrade() else { return };
        let gen = self.video.gen.get() + 1;
        self.video.gen.set(gen);
        let output = self.video_output_size();
        let duration_ms = item.meta.duration_ms.unwrap_or(0);

        let v = ui.global::<Video>();
        v.set_active(true);
        v.set_started(false);
        v.set_playing(false);
        v.set_ended(false);
        v.set_buffering(false);
        v.set_error("".into());
        v.set_position_ms(0);
        v.set_duration_ms(ms_i32(duration_ms));

        let opened = self.platform.open_player(
            item,
            output.0,
            output.1,
            true,
            move || post(move |app| app.on_video_frame(gen)),
            move |ev| post(move |app| app.on_video_event(gen, ev)),
        );
        match opened {
            Ok(player) => {
                player.set_volume(self.video.volume.get());
                player.set_muted(self.video.muted.get());
                // A slideshow moves on when a video ends, so it never loops.
                player.set_looping(self.video.looping.get() && !self.slide_active());
                player.set_rate(self.video.rate.get());
                *self.video.session.borrow_mut() = Some(Session {
                    gen,
                    id: item.id,
                    player,
                    duration_ms,
                    position_ms: 0,
                    playing: false,
                    ended: false,
                    got_frame: false,
                    scrubbing: false,
                    last_seek: None,
                    pending_seek: None,
                    output,
                    natural: (0, 0),
                });
            }
            Err(e) => self.video_failed(item.id, format!("{e:#}")),
        }
    }

    /// Drop the player (stops audio, joins its thread) and reset the controls.
    pub fn stop_video(&self) {
        let session = self.video.session.borrow_mut().take();
        self.video.seek_timer.stop();
        self.video.resize_timer.stop();
        drop(session);
        if let Some(ui) = self.ui.upgrade() {
            let v = ui.global::<Video>();
            v.set_active(false);
            v.set_started(false);
            v.set_playing(false);
            v.set_ended(false);
            v.set_buffering(false);
            v.set_error("".into());
            v.set_position_ms(0);
        }
    }

    /// Stop the video if it is `id` (e.g. before moving the file to the Recycle Bin).
    pub fn stop_video_of(&self, id: i64) {
        let playing_it = self.video.session.borrow().as_ref().is_some_and(|s| s.id == id);
        if playing_it {
            self.stop_video();
        }
    }

    /// True once live frames replaced the poster of `id`.
    pub fn video_showing_frames(&self, id: i64) -> bool {
        self.video.session.borrow().as_ref().is_some_and(|s| s.id == id && s.got_frame)
    }

    fn video_failed(&self, id: i64, msg: String) {
        log::warn!("video {id}: {msg}");
        self.stop_video();
        self.slide_video_failed();
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<Video>().set_error(msg.into());
        ui.set_viewer_loading(false);
        if let Some(poster) = self.viewer.borrow().poster(id).or_else(|| self.thumbs.borrow().peek(id)) {
            ui.set_viewer_image(poster);
        }
    }

    pub fn on_video_frame(&self, gen: u64) {
        let taken = {
            let mut guard = self.video.session.borrow_mut();
            let Some(s) = guard.as_mut().filter(|s| s.gen == gen) else { return };
            let frame = s.player.take_frame();
            let first = frame.is_some() && !s.got_frame;
            if frame.is_some() {
                s.got_frame = true;
            }
            frame.map(|f| (f, first))
        };
        let Some((rgba, first)) = taken else { return };
        let Some(ui) = self.ui.upgrade() else { return };
        match util::to_pixel_buffer(&rgba) {
            Ok(buffer) => {
                ui.set_viewer_image(Image::from_rgba8(buffer));
                if first {
                    ui.set_viewer_loading(false);
                    ui.global::<Video>().set_started(true);
                }
            }
            Err(e) => log::debug!("video frame dropped: {e:#}"),
        }
    }

    pub fn on_video_event(&self, gen: u64, ev: PlayerEvent) {
        let Some(ui) = self.ui.upgrade() else { return };
        let v = ui.global::<Video>();
        let mut advance = false;
        let mut slide_ended = false;
        let failed = {
            let mut guard = self.video.session.borrow_mut();
            let Some(s) = guard.as_mut().filter(|s| s.gen == gen) else { return };
            match ev {
                PlayerEvent::Loaded { duration_ms, width, height } => {
                    log::debug!("video {} loaded: {width}x{height}, {duration_ms} ms", s.id);
                    if duration_ms > 0 {
                        s.duration_ms = duration_ms;
                        v.set_duration_ms(ms_i32(duration_ms));
                    }
                    if width > 0 && height > 0 {
                        // The zoom works in the video's own pixels.
                        s.natural = (width, height);
                        let z = ui.global::<Zoom>();
                        z.set_full_w(width as i32);
                        z.set_full_h(height as i32);
                    }
                    None
                }
                PlayerEvent::Playing => {
                    s.playing = true;
                    s.ended = false;
                    v.set_playing(true);
                    v.set_ended(false);
                    None
                }
                PlayerEvent::Paused => {
                    s.playing = false;
                    v.set_playing(false);
                    None
                }
                PlayerEvent::Ended => {
                    s.playing = false;
                    s.ended = true;
                    if s.duration_ms > 0 {
                        s.position_ms = s.duration_ms;
                        v.set_position_ms(ms_i32(s.duration_ms));
                    }
                    v.set_playing(false);
                    v.set_ended(true);
                    if self.slide_active() {
                        slide_ended = true;
                    } else {
                        advance = self.video.shuffle.get() && !self.video.looping.get();
                    }
                    None
                }
                PlayerEvent::Position { position_ms } => {
                    let settling = s.last_seek.is_some_and(|t| t.elapsed() < SEEK_SETTLE);
                    if !s.scrubbing && !settling {
                        s.position_ms = s.clamp(position_ms);
                        v.set_position_ms(ms_i32(s.position_ms));
                    }
                    None
                }
                PlayerEvent::Buffering(b) => {
                    v.set_buffering(b);
                    None
                }
                PlayerEvent::Error(msg) => Some((s.id, msg)),
            }
        };
        if let Some((id, msg)) = failed {
            self.video_failed(id, msg);
        } else if slide_ended {
            self.slide_video_ended();
        } else if advance {
            self.shuffle_next();
        }
    }

    /// Zoomed in past the frame: ask the player for bigger frames (once).
    pub fn video_need_detail(&self) {
        self.with_session(|s| {
            let (w, h) = s.natural;
            if w == 0 || h == 0 {
                return;
            }
            let k = (ZOOM_OUTPUT as f64 / w.max(h) as f64).min(1.0);
            let target = (((w as f64 * k).round() as u32).max(16), ((h as f64 * k).round() as u32).max(16));
            if target.0 > s.output.0 || target.1 > s.output.1 {
                s.output = target;
                s.player.set_output_size(target.0, target.1);
            }
        });
    }

    // -----------------------------------------------------------------------
    // Controls

    pub fn video_toggle(&self) {
        let state = self.with_session(|s| {
            if s.ended {
                s.player.seek(0);
                s.player.play();
                s.ended = false;
                s.playing = true;
                s.position_ms = 0;
                s.last_seek = Some(Instant::now());
            } else if s.playing {
                s.player.pause();
                s.playing = false;
            } else {
                s.player.play();
                s.playing = true;
            }
            (s.playing, s.position_ms)
        });
        if let (Some((playing, position)), Some(ui)) = (state, self.ui.upgrade()) {
            let v = ui.global::<Video>();
            v.set_playing(playing);
            v.set_ended(false);
            v.set_position_ms(ms_i32(position));
        }
    }

    pub fn video_pause(&self) {
        let paused = self.with_session(|s| {
            if s.playing {
                s.player.pause();
                s.playing = false;
            }
        });
        if let (Some(()), Some(ui)) = (paused, self.ui.upgrade()) {
            ui.global::<Video>().set_playing(false);
        }
    }

    /// Play a paused video (the slideshow resuming); an ended one starts over.
    pub fn video_resume(&self) {
        let paused = self.with_session(|s| !s.playing).unwrap_or(false);
        if paused {
            self.video_toggle();
        }
    }

    /// Give the player the repeat setting of the controls (after a slideshow).
    pub fn video_apply_loop(&self) {
        let looping = self.video.looping.get();
        self.with_session(|s| s.player.set_looping(looping));
    }

    /// Replay from the start (the toggle restarts an ended video).
    pub fn video_replay(&self) {
        let ended = self.with_session(|s| {
            s.ended = true;
        });
        if ended.is_some() {
            self.video_toggle();
        }
    }

    fn seek_now(&self, ms: u64) {
        let position = self.with_session(|s| {
            let ms = s.clamp(ms);
            s.player.seek(ms);
            s.last_seek = Some(Instant::now());
            s.position_ms = ms;
            s.ended = false;
            ms
        });
        if let (Some(position), Some(ui)) = (position, self.ui.upgrade()) {
            let v = ui.global::<Video>();
            v.set_position_ms(ms_i32(position));
            v.set_ended(false);
        }
    }

    /// Seek bar: `fraction` of the duration. While dragging (`done` false)
    /// seeks are throttled; the release always seeks.
    pub fn video_scrub(&self, fraction: f32, done: bool) {
        let Some(target) = self.with_session(|s| (fraction.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64) else {
            return;
        };
        if done {
            self.video.seek_timer.stop();
            self.with_session(|s| {
                s.scrubbing = false;
                s.pending_seek = None;
            });
            self.seek_now(target);
            return;
        }
        let wait = self
            .with_session(|s| {
                s.scrubbing = true;
                let wait = s.last_seek.map(|t| SEEK_INTERVAL.saturating_sub(t.elapsed())).unwrap_or_default();
                if !wait.is_zero() {
                    s.pending_seek = Some(target);
                }
                wait
            })
            .unwrap_or_default();
        if wait.is_zero() {
            self.seek_now(target);
        } else if !self.video.seek_timer.running() {
            self.video.seek_timer.start(TimerMode::SingleShot, wait, || {
                with_app(|a| {
                    if let Some(t) = a.with_session(|s| s.pending_seek.take()).flatten() {
                        a.seek_now(t);
                    }
                })
            });
        }
    }

    pub fn video_seek_by(&self, delta_ms: i32) {
        if let Some(target) = self.with_session(|s| (s.position_ms as i64 + delta_ms as i64).max(0) as u64) {
            self.seek_now(target);
        }
    }

    pub fn video_seek_fraction(&self, fraction: f32) {
        if let Some(target) = self.with_session(|s| (fraction.clamp(0.0, 1.0) as f64 * s.duration_ms as f64) as u64) {
            self.seek_now(target);
        }
    }

    fn apply_audio(&self) {
        let (volume, muted) = (self.video.volume.get(), self.video.muted.get());
        self.with_session(|s| {
            s.player.set_volume(volume);
            s.player.set_muted(muted);
        });
        self.sync_video_prefs();
    }

    /// Volume slider; `done` when the drag ends (then it is saved).
    pub fn video_set_volume(&self, volume: f32, done: bool) {
        let volume = volume.clamp(0.0, 1.0);
        self.video.volume.set(volume);
        if volume > 0.0 {
            self.video.muted.set(false);
        }
        self.apply_audio();
        if done {
            self.persist_video_prefs();
        }
    }

    /// Up / Down keys. Turning it up while muted unmutes from silence.
    pub fn video_volume_step(&self, delta: f32) {
        let muted = self.video.muted.get();
        if muted && delta < 0.0 {
            return;
        }
        let current = if muted { 0.0 } else { self.video.volume.get() };
        self.video_set_volume(((current + delta) * 20.0).round() / 20.0, true);
    }

    pub fn video_toggle_mute(&self) {
        let muted = !self.video.muted.get();
        self.video.muted.set(muted);
        if !muted && self.video.volume.get() < 0.01 {
            self.video.volume.set(0.5);
        }
        self.apply_audio();
        self.persist_video_prefs();
    }

    pub fn video_toggle_loop(&self) {
        let looping = !self.video.looping.get();
        self.video.looping.set(looping);
        self.with_session(|s| s.player.set_looping(looping));
        self.sync_video_prefs();
        self.persist_video_prefs();
    }

    pub fn video_toggle_shuffle(&self) {
        let on = !self.video.shuffle.get();
        self.video.shuffle.set(on);
        self.sync_video_prefs();
        self.persist_video_prefs();
        self.refresh_has_next();
        self.show_hint(if on { "Shuffle: on" } else { "Shuffle: off" });
    }

    /// Repeat from the keyboard (`R`), with a hint.
    pub fn video_toggle_loop_hint(&self) {
        self.video_toggle_loop();
        self.show_hint(if self.video.looping.get() { "Repeat: on" } else { "Repeat: off" });
    }

    /// Play a random other video of the list. False when there is none.
    pub fn shuffle_next(&self) -> bool {
        let current = self.viewer.borrow().flat;
        let r = self.next_random();
        let grid = &self.grid;
        let target = pick_random_video(grid.len(), current, |i| grid.is_video_at(i), r);
        match target {
            Some(flat) => {
                self.show_viewer_at(flat);
                true
            }
            None => false,
        }
    }

    pub fn shuffle_on(&self) -> bool {
        self.video.shuffle.get()
    }

    fn apply_rate(&self, rate: f32) {
        self.video.rate.set(rate);
        self.with_session(|s| s.player.set_rate(rate));
        self.sync_video_prefs();
    }

    /// Speed list.
    pub fn video_set_rate(&self, rate: f32) {
        let rate = RATES.iter().copied().find(|r| (r - rate).abs() < 0.001).unwrap_or(1.0);
        self.apply_rate(rate);
    }

    /// `Shift+.` / `Shift+,`: one step faster / slower, with a hint.
    pub fn video_rate_step(&self, dir: i32) {
        let rate = step_rate(self.video.rate.get(), dir);
        self.apply_rate(rate);
        self.show_hint(&format!("Speed {}", rate_label(rate)));
    }

    pub fn toggle_fullscreen(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let on = !ui.global::<Video>().get_fullscreen();
        self.set_fullscreen(on);
    }

    pub fn set_fullscreen(&self, on: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.global::<Video>().get_fullscreen() == on {
            return;
        }
        ui.window().set_fullscreen(on);
        ui.global::<Video>().set_fullscreen(on);
    }

    /// The viewer changed size: rescale frames once it settles.
    pub fn video_resized(&self) {
        if self.video.session.borrow().is_none() {
            return;
        }
        self.video.resize_timer.start(TimerMode::SingleShot, RESIZE_DEBOUNCE, || {
            with_app(|a| {
                let size = a.video_output_size();
                a.with_session(|s| {
                    if s.output != size {
                        s.output = size;
                        s.player.set_output_size(size.0, size.1);
                    }
                });
            })
        });
    }

    /// Dev aid for screenshots: `IG_OPEN_VIDEO=1` opens the first video.
    pub fn maybe_open_first_video(&self) {
        if !self.video.open_first_pending.get() {
            return;
        }
        let first = (0..self.grid.len()).find(|&f| self.grid.item_at(f).is_some_and(|it| it.kind == MediaKind::Video));
        if let Some(flat) = first {
            self.video.open_first_pending.set(false);
            self.show_viewer_at(flat);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_video_skips_current_and_photos() {
        // 0 photo, 1 video, 2 photo, 3 video, 4 video
        let kinds = [false, true, false, true, true];
        for r in 0..50u64 {
            let p = pick_random_video(5, 3, |i| kinds[i], r).unwrap();
            assert!(p == 1 || p == 4, "picked {p}");
        }
        // Every candidate is reachable.
        let seen: std::collections::HashSet<_> = (0..10u64).filter_map(|r| pick_random_video(5, 3, |i| kinds[i], r)).collect();
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn random_video_handles_none_and_one() {
        assert_eq!(pick_random_video(0, 0, |_| true, 7), None);
        assert_eq!(pick_random_video(1, 0, |_| true, 7), None);
        // Only the current one is a video.
        assert_eq!(pick_random_video(3, 1, |i| i == 1, 7), None);
        // Photos only.
        assert_eq!(pick_random_video(3, 0, |_| false, 7), None);
        // Exactly one other video.
        assert_eq!(pick_random_video(3, 0, |i| i == 2, 12345), Some(2));
    }

    #[test]
    fn rate_steps_stop_at_the_ends() {
        assert_eq!(step_rate(1.0, 1), 1.25);
        assert_eq!(step_rate(1.0, -1), 0.75);
        assert_eq!(step_rate(2.0, 1), 2.0);
        assert_eq!(step_rate(0.25, -1), 0.25);
        assert_eq!(step_rate(1.3, 1), 1.25); // unknown value counts as 1x
        assert_eq!(rate_label(1.0), "1\u{00D7}");
        assert_eq!(rate_label(1.5), "1.5\u{00D7}");
        assert_eq!(rate_label(0.25), "0.25\u{00D7}");
    }
}
