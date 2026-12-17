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
use crate::{util, Video};

/// Scrubbing seeks at most this often (the final seek on release always goes out).
const SEEK_INTERVAL: Duration = Duration::from_millis(100);
const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);
/// Position reports this soon after a seek may still describe the old position.
const SEEK_SETTLE: Duration = Duration::from_millis(350);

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
        self.video.open_first_pending.set(std::env::var("IG_OPEN_VIDEO").is_ok_and(|v| v == "1"));
        self.sync_video_prefs();
    }

    fn sync_video_prefs(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let v = ui.global::<Video>();
        v.set_volume(self.video.volume.get());
        v.set_muted(self.video.muted.get());
        v.set_looping(self.video.looping.get());
    }

    fn persist_video_prefs(&self) {
        self.backend.set_setting(keys::VOLUME, &format!("{:.2}", self.video.volume.get()));
        self.backend.set_setting(keys::MUTED, if self.video.muted.get() { "1" } else { "0" });
        self.backend.set_setting(keys::LOOP, if self.video.looping.get() { "1" } else { "0" });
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
                player.set_looping(self.video.looping.get());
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
        }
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
