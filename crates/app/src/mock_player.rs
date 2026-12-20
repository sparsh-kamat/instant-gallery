//! Mock video player for mock mode: honours the `gallery_win::VideoPlayer`
//! contract (events, "latest wins" frame slot, play / pause / seek / loop /
//! resize) with a thread that draws an animated test pattern at ~30 fps.
//!
//! Each frame shows a drifting gradient, a bouncing block, a progress strip
//! and the timestamp plus frame number as big seven-segment digits, so
//! seeking, pausing and looping can be checked by eye.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gallery_win::{PlayerEvent, Rgba};

use crate::util::{hsl, mix64, unit};

const FRAME: Duration = Duration::from_millis(33);
const POSITION_EVERY: Duration = Duration::from_millis(250);
/// How long "opening the file" takes.
const OPEN_DELAY: Duration = Duration::from_millis(350);

/// What the mock should pretend to play.
pub struct MockVideo {
    pub id: i64,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    /// Fail after loading, to exercise the error UI.
    pub fail: bool,
}

struct State {
    playing: bool,
    position_ms: u64,
    seek_to: Option<u64>,
    looping: bool,
    rate: f32,
    volume: f32,
    muted: bool,
    max_w: u32,
    max_h: u32,
    /// Something changed that needs a new frame even while paused.
    dirty: bool,
    loaded: bool,
    stop: bool,
    events: Vec<PlayerEvent>,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    frame: Mutex<Option<Rgba>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct MockPlayer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl MockPlayer {
    pub fn open(
        video: MockVideo,
        max_w: u32,
        max_h: u32,
        autoplay: bool,
        on_frame_ready: impl Fn() + Send + Sync + 'static,
        on_event: impl Fn(PlayerEvent) + Send + Sync + 'static,
    ) -> MockPlayer {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                playing: false,
                position_ms: 0,
                seek_to: None,
                looping: false,
                rate: 1.0,
                volume: 1.0,
                muted: false,
                max_w: max_w.max(1),
                max_h: max_h.max(1),
                dirty: true,
                loaded: false,
                stop: false,
                events: Vec::new(),
            }),
            cv: Condvar::new(),
            frame: Mutex::new(None),
        });
        let worker = shared.clone();
        let thread = thread::Builder::new()
            .name("mock-player".into())
            .spawn(move || run(worker, video, autoplay, on_frame_ready, on_event))
            .map_err(|e| log::error!("mock player thread: {e}"))
            .ok();
        MockPlayer { shared, thread }
    }

    pub fn take_frame(&self) -> Option<Rgba> {
        self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn play(&self) {
        let mut st = self.shared.lock();
        if !st.playing {
            st.playing = true;
            st.events.push(PlayerEvent::Playing);
            self.shared.cv.notify_all();
        }
    }

    pub fn pause(&self) {
        let mut st = self.shared.lock();
        if st.playing {
            st.playing = false;
            st.events.push(PlayerEvent::Paused);
            self.shared.cv.notify_all();
        }
    }

    pub fn is_playing(&self) -> bool {
        self.shared.lock().playing
    }

    pub fn seek(&self, position_ms: u64) {
        let mut st = self.shared.lock();
        st.seek_to = Some(position_ms);
        self.shared.cv.notify_all();
    }

    pub fn set_volume(&self, volume: f32) {
        let mut st = self.shared.lock();
        st.volume = volume.clamp(0.0, 1.0);
        log::debug!("[mock player] volume {:.2} (muted: {})", st.volume, st.muted);
    }

    pub fn set_muted(&self, muted: bool) {
        let mut st = self.shared.lock();
        st.muted = muted;
        log::debug!("[mock player] muted {muted} (volume {:.2})", st.volume);
    }

    pub fn set_looping(&self, looping: bool) {
        self.shared.lock().looping = looping;
    }

    pub fn set_rate(&self, rate: f32) {
        self.shared.lock().rate = if rate.is_finite() && rate > 0.0 { rate } else { 1.0 };
    }

    pub fn set_output_size(&self, max_w: u32, max_h: u32) {
        let mut st = self.shared.lock();
        if (st.max_w, st.max_h) != (max_w.max(1), max_h.max(1)) {
            st.max_w = max_w.max(1);
            st.max_h = max_h.max(1);
            st.dirty = true;
            self.shared.cv.notify_all();
        }
    }
}

impl Drop for MockPlayer {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    shared: Arc<Shared>,
    video: MockVideo,
    autoplay: bool,
    on_frame_ready: impl Fn(),
    on_event: impl Fn(PlayerEvent),
) {
    // "Open the file".
    {
        let deadline = Instant::now() + OPEN_DELAY;
        let mut st = shared.lock();
        while !st.stop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = shared.cv.wait_timeout(st, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
        if st.stop {
            return;
        }
    }
    if video.fail {
        on_event(PlayerEvent::Error("This video uses a format Instant Gallery can't play (mock error).".into()));
        return;
    }
    let duration = video.duration_ms.max(1);
    on_event(PlayerEvent::Loaded { duration_ms: duration, width: video.width, height: video.height });
    {
        let mut st = shared.lock();
        st.loaded = true;
        if autoplay && !st.playing {
            st.playing = true;
            st.events.push(PlayerEvent::Playing);
        }
    }

    let mut last_tick = Instant::now();
    let mut last_report: Option<Instant> = None;
    let mut frame_no: u64 = 0;
    loop {
        let mut events = Vec::new();
        let (position, w, h, playing) = {
            let mut st = shared.lock();
            // Paused with nothing to do: sleep until a command arrives.
            while !st.stop && !st.playing && st.seek_to.is_none() && !st.dirty && st.events.is_empty() {
                st = shared.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                last_tick = Instant::now();
            }
            if st.stop {
                return;
            }
            let now = Instant::now();
            events.append(&mut st.events);
            if let Some(t) = st.seek_to.take() {
                st.position_ms = t.min(duration);
                events.push(PlayerEvent::Position { position_ms: st.position_ms });
                last_report = Some(now);
            }
            if st.playing {
                // Playing from the very end restarts, like a <video> element.
                if st.position_ms >= duration {
                    st.position_ms = 0;
                }
                st.position_ms += (now.duration_since(last_tick).as_millis() as f64 * st.rate as f64) as u64;
                if st.position_ms >= duration {
                    if st.looping {
                        st.position_ms %= duration;
                    } else {
                        st.position_ms = duration;
                        st.playing = false;
                        events.push(PlayerEvent::Position { position_ms: duration });
                        events.push(PlayerEvent::Ended);
                    }
                }
                frame_no += 1;
            }
            last_tick = now;
            st.dirty = false;
            let (w, h) = fit(video.width, video.height, st.max_w, st.max_h);
            (st.position_ms, w, h, st.playing)
        };

        let frame = render(video.id, w, h, position, duration, frame_no);
        {
            let mut slot = shared.frame.lock().unwrap_or_else(|e| e.into_inner());
            let was_taken = slot.is_none();
            *slot = Some(frame);
            drop(slot);
            if was_taken {
                on_frame_ready();
            }
        }
        for ev in events {
            on_event(ev);
        }
        if playing {
            if last_report.is_none_or(|t| t.elapsed() >= POSITION_EVERY) {
                on_event(PlayerEvent::Position { position_ms: position });
                last_report = Some(Instant::now());
            }
            // Wait for the next frame; commands wake us early.
            let next = last_tick + FRAME;
            let st = shared.lock();
            let now = Instant::now();
            if next > now && !st.stop && st.seek_to.is_none() && st.events.is_empty() {
                let _ = shared.cv.wait_timeout(st, next - now);
            }
        }
    }
}

/// Fit `w` x `h` inside `max_w` x `max_h`, never scaling up.
fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let s = (max_w as f32 / w).min(max_h as f32 / h).min(1.0);
    (((w * s).round() as u32).max(1), ((h * s).round() as u32).max(1))
}

// ---------------------------------------------------------------------------
// Test pattern

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Canvas {
    fn fill(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, rgb: [u8; 3]) {
        let (x0, x1) = (x0.clamp(0, self.w as i64) as usize, x1.clamp(0, self.w as i64) as usize);
        let (y0, y1) = (y0.clamp(0, self.h as i64) as usize, y1.clamp(0, self.h as i64) as usize);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let pixel = [rgb[0], rgb[1], rgb[2], 255];
        // Build one row, then copy it: cheap even in debug builds.
        let row: Vec<u8> = pixel.iter().copied().cycle().take((x1 - x0) * 4).collect();
        for y in y0..y1 {
            let start = (y * self.w + x0) * 4;
            self.px[start..start + row.len()].copy_from_slice(&row);
        }
    }

    /// Seven-segment text (digits, ':' and '.'), `u` = stroke width.
    fn text(&mut self, s: &str, x: i64, y: i64, u: i64, rgb: [u8; 3]) {
        let mut cx = x;
        for ch in s.chars() {
            match ch {
                ':' => {
                    self.fill(cx + u, y + 2 * u, cx + 2 * u, y + 3 * u, rgb);
                    self.fill(cx + u, y + 7 * u, cx + 2 * u, y + 8 * u, rgb);
                    cx += 3 * u;
                }
                '.' => {
                    self.fill(cx + u, y + 9 * u, cx + 2 * u, y + 10 * u, rgb);
                    cx += 3 * u;
                }
                d if d.is_ascii_digit() => {
                    let segs = SEGMENTS[d as usize - '0' as usize];
                    let bars: [(i64, i64, i64, i64); 7] = [
                        (u, 0, 5 * u, u),             // a
                        (5 * u, u, 6 * u, 5 * u),     // b
                        (5 * u, 5 * u, 6 * u, 9 * u), // c
                        (u, 9 * u, 5 * u, 10 * u),    // d
                        (0, 5 * u, u, 9 * u),         // e
                        (0, u, u, 5 * u),             // f
                        (u, 9 * u / 2, 5 * u, 11 * u / 2), // g
                    ];
                    for (i, (a, b, c, d)) in bars.iter().enumerate() {
                        if segs & (1 << i) != 0 {
                            self.fill(cx + a, y + b, cx + c, y + d, rgb);
                        }
                    }
                    cx += 8 * u;
                }
                _ => cx += 4 * u,
            }
        }
    }
}

/// Segment bits (a = bit 0 ... g = bit 6) for 0-9.
const SEGMENTS: [u8; 10] = [0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x07, 0x7F, 0x6F];

fn text_width(s: &str, u: i64) -> i64 {
    s.chars().map(|c| if c.is_ascii_digit() { 8 * u } else if c == ':' || c == '.' { 3 * u } else { 4 * u }).sum::<i64>() - 2 * u
}

fn to_u8(c: [f32; 3]) -> [u8; 3] {
    [(c[0].clamp(0.0, 1.0) * 255.0) as u8, (c[1].clamp(0.0, 1.0) * 255.0) as u8, (c[2].clamp(0.0, 1.0) * 255.0) as u8]
}

fn render(id: i64, w: u32, h: u32, position_ms: u64, duration_ms: u64, frame_no: u64) -> Rgba {
    let (wu, hu) = (w as usize, h as usize);
    let mut c = Canvas { w: wu, h: hu, px: vec![0; wu * hu * 4] };
    let t = position_ms as f32 / 1000.0;
    let base = unit(mix64(id as u64 ^ 0xF00D)) * 360.0;

    // Drifting gradient: a few horizontal bands, each one precomputed row.
    const BANDS: usize = 24;
    let band_rows: Vec<Vec<u8>> = (0..BANDS)
        .map(|b| {
            let v = (b as f32 + 0.5) / BANDS as f32;
            let mut row = Vec::with_capacity(wu * 4);
            for x in 0..wu {
                let u = (x as f32 + 0.5) / wu as f32;
                let hue = base + t * 30.0 + u * 90.0 + (t * 0.8 + u * 5.0).sin() * 18.0 + v * 40.0;
                let rgb = to_u8(hsl(hue, 0.55, 0.22 + 0.22 * (1.0 - v)));
                row.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            row
        })
        .collect();
    for y in 0..hu {
        let band = (y * BANDS / hu.max(1)).min(BANDS - 1);
        c.px[y * wu * 4..(y + 1) * wu * 4].copy_from_slice(&band_rows[band]);
    }

    let (wi, hi) = (w as i64, h as i64);
    // Bouncing block.
    let s = (hi / 8).max(4);
    let bx = ((((t * 1.3).sin() * 0.5 + 0.5) * (wi - s) as f32) as i64).max(0);
    let by = ((((t * 1.9).cos() * 0.5 + 0.5) * (hi - s) as f32) as i64).max(0);
    c.fill(bx, by, bx + s, by + s, to_u8(hsl(base + 180.0 + t * 30.0, 0.7, 0.6)));

    // Progress strip along the top.
    let frac = (position_ms as f32 / duration_ms.max(1) as f32).clamp(0.0, 1.0);
    let strip = (hi / 90).max(2);
    c.fill(0, 0, wi, strip, [40, 40, 40]);
    c.fill(0, 0, (wi as f32 * frac) as i64, strip, [255, 255, 255]);

    // Timestamp and frame counter.
    let secs = position_ms / 1000;
    let stamp = format!("{}:{:02}.{}", secs / 60, secs % 60, (position_ms % 1000) / 100);
    let u = (hi / 40).max(2);
    let tw = text_width(&stamp, u);
    let (tx, ty) = ((wi - tw) / 2, hi / 2 - 7 * u);
    let sh = (u / 3).max(1);
    c.text(&stamp, tx + sh, ty + sh, u, [0, 0, 0]);
    c.text(&stamp, tx, ty, u, [255, 255, 255]);
    let counter = frame_no.to_string();
    let u2 = (u / 2).max(1);
    let cw = text_width(&counter, u2);
    c.text(&counter, (wi - cw) / 2, ty + 12 * u, u2, [230, 230, 230]);

    Rgba { width: w, height: h, pixels: c.px }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn plays_seeks_and_ends() {
        let frames = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::new()));
        let (f, e) = (frames.clone(), events.clone());
        let player = MockPlayer::open(
            MockVideo { id: 7, width: 1920, height: 1080, duration_ms: 900, fail: false },
            320,
            240,
            true,
            move || {
                f.fetch_add(1, Ordering::SeqCst);
            },
            move |ev| e.lock().unwrap().push(ev),
        );
        thread::sleep(Duration::from_millis(600));
        let frame = player.take_frame().expect("a frame");
        assert_eq!((frame.width, frame.height), (320, 180));
        assert!(player.is_playing());
        player.seek(850);
        thread::sleep(Duration::from_millis(500));
        assert!(!player.is_playing());
        let events = events.lock().unwrap().clone();
        assert!(matches!(events[0], PlayerEvent::Loaded { duration_ms: 900, width: 1920, height: 1080 }));
        assert!(events.contains(&PlayerEvent::Playing));
        assert!(events.contains(&PlayerEvent::Ended));
        assert!(frames.load(Ordering::SeqCst) >= 2);
    }
}
