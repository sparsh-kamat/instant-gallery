//! Mock mode (`IG_MOCK=1` or `--mock`): a fake library of a few thousand
//! photos and videos with generated "art" thumbnails, so the UI can be built
//! and profiled without the real indexer or Windows shell.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use chrono::{Datelike, Local, TimeZone};
use gallery_core::library::LibraryEvent;
use gallery_core::timeline::{Row, Section};
use gallery_core::{Filter, MediaItem, MediaKind, Metadata, SortKey};
use gallery_win::Rgba;

use crate::backend::{EventSink, ThumbSink};
use crate::util::{hsl, mix64, unit};

const YEAR: i64 = 365 * 86_400;

pub fn mock_roots() -> Vec<PathBuf> {
    vec![PathBuf::from(r"C:\Users\Instant Gallery\Pictures"), PathBuf::from(r"C:\Users\Instant Gallery\Videos")]
}

/// Aspect ratio (width / height) of a mock item, stable per id.
fn aspect(id: i64) -> f32 {
    match mix64(id as u64 ^ 0xA5A5) % 10 {
        0..=4 => 4.0 / 3.0,
        5 | 6 => 3.0 / 4.0,
        7 => 16.0 / 9.0,
        8 => 9.0 / 16.0,
        _ => 1.0,
    }
}

/// Generate `count` items spread over ~4 years, clustered into "events".
fn generate(count: usize, roots: &[PathBuf], first_id: i64, seed: u64) -> Vec<MediaItem> {
    let now = Local::now().timestamp();
    let events: Vec<i64> = (0..(count / 12).max(8))
        .map(|e| now - (unit(mix64(seed ^ (e as u64 * 7919))) * 4.0 * YEAR as f32) as i64)
        .collect();
    let mut out: Vec<(i64, bool, u64)> = (0..count)
        .map(|i| {
            let h = mix64(seed.wrapping_add(i as u64));
            let ev = events[(h % events.len() as u64) as usize];
            let t = (ev + (unit(mix64(h)) * 2.5 * 86_400.0) as i64).min(now);
            let video = unit(mix64(h ^ 0x51)) < 0.08;
            (t, video, h)
        })
        .collect();
    // Ids follow time so neighbouring tiles share a palette, like a real event.
    out.sort_by_key(|(t, _, _)| *t);

    let pictures = roots.first().cloned().unwrap_or_else(|| PathBuf::from(r"C:\Pictures"));
    let videos = roots.get(1).cloned().unwrap_or_else(|| pictures.clone());
    out.into_iter()
        .enumerate()
        .map(|(i, (t, video, h))| {
            let id = first_id + i as i64;
            let dt = Local.timestamp_opt(t, 0).single().unwrap_or_else(Local::now);
            let stamp = dt.format("%Y%m%d_%H%M%S");
            let nested = roots.len() > 1;
            let (path, kind) = if video {
                let dir = if !nested {
                    pictures.join("Videos")
                } else if h % 100 < 65 {
                    videos.join("Captures")
                } else {
                    videos.join("Family").join("Birthdays")
                };
                (dir.join(format!("VID_{stamp}.mp4")), MediaKind::Video)
            } else if h % 23 == 0 {
                (
                    pictures.join("Screenshots").join(format!("Screenshot {}.png", dt.format("%Y-%m-%d %H%M%S"))),
                    MediaKind::Photo,
                )
            } else {
                let dir = if !nested {
                    pictures.join(format!("{}", dt.year()))
                } else {
                    match h % 100 {
                        0..=49 => pictures.join("Camera Roll").join(format!("{}", dt.year())),
                        50..=64 => pictures.join("Trips").join("Goa 2026"),
                        65..=79 => pictures.join("Trips").join("Manali"),
                        _ => pictures.join("WhatsApp Images"),
                    }
                };
                (dir.join(format!("IMG_{stamp}.jpg")), MediaKind::Photo)
            };
            let a = aspect(id);
            let (w, hgt) = if a >= 1.0 { (4032, (4032.0 / a) as u32) } else { ((4032.0 * a) as u32, 4032) };
            let duration_ms = video.then(|| {
                let r = unit(mix64(h ^ 0xD0));
                (2_000.0 + r * r * r * 600_000.0) as u64
            });
            // A third of the files were edited later; a tenth have no EXIF date.
            let edited_later = mix64(h ^ 9).is_multiple_of(3);
            let edit_delay = (mix64(h ^ 11) % (200 * 86_400)) as i64;
            MediaItem {
                id,
                path,
                kind,
                size: 500_000 + mix64(h ^ 3) % 9_000_000,
                modified: if edited_later { t + edit_delay } else { t },
                created: t,
            favorite: false,
                meta: Metadata {
                    taken: (!mix64(h ^ 0x77).is_multiple_of(10)).then_some(t),
                    width: Some(w),
                    height: Some(hgt),
                    duration_ms,
                },
            }
        })
        .collect()
}

struct MockState {
    items: Vec<MediaItem>,
    roots: Vec<PathBuf>,
    next_id: i64,
}

/// Stand-in for `gallery_core::library::LibraryHandle`.
pub struct MockLibrary {
    state: Arc<Mutex<MockState>>,
    sink: EventSink,
    settings: Mutex<HashMap<String, String>>,
    count: usize,
    /// The fake first scan has been started.
    scanned: Arc<AtomicBool>,
}

impl MockLibrary {
    /// Start with an empty cache. With `scan_on_start` the fake first scan
    /// (progress for ~1.2 s, then everything) runs at once; without it, on
    /// the first `rescan`, like the real library.
    pub fn start(count: usize, scan_on_start: bool, sink: EventSink) -> MockLibrary {
        let roots = mock_roots();
        let state = Arc::new(Mutex::new(MockState { items: Vec::new(), roots, next_id: 1 }));
        let lib = MockLibrary {
            state,
            sink: sink.clone(),
            settings: Mutex::new(HashMap::new()),
            count,
            scanned: Arc::new(AtomicBool::new(false)),
        };
        thread::spawn(move || sink(LibraryEvent::Items(Arc::new(Vec::new()))));
        if scan_on_start {
            lib.first_scan();
        }
        lib
    }

    fn first_scan(&self) {
        self.scanned.store(true, Ordering::SeqCst);
        let (state, sink, count) = (self.state.clone(), self.sink.clone(), self.count);
        thread::spawn(move || {
            let roots = state.lock().map(|s| s.roots.clone()).unwrap_or_default();
            let steps = 24;
            for s in 0..=steps {
                thread::sleep(Duration::from_millis(50));
                sink(LibraryEvent::Progress { done: count * s / steps, total: count });
            }
            let items = generate(count, &roots, 1, 0x5EED);
            let snapshot = {
                let Ok(mut st) = state.lock() else { return };
                st.next_id = items.len() as i64 + 1;
                st.items = items;
                Arc::new(st.items.clone())
            };
            sink(LibraryEvent::Items(snapshot));
            sink(LibraryEvent::ScanFinished);
        });
    }

    fn snapshot(&self) -> Option<Arc<Vec<MediaItem>>> {
        self.state.lock().ok().map(|st| Arc::new(st.items.clone()))
    }

    pub fn rescan(&self) {
        if !self.scanned.load(Ordering::SeqCst) {
            return self.first_scan();
        }
        let sink = self.sink.clone();
        let total = self.state.lock().map(|s| s.items.len() / 20).unwrap_or(0).max(1);
        thread::spawn(move || {
            for s in 0..=10 {
                thread::sleep(Duration::from_millis(60));
                sink(LibraryEvent::Progress { done: total * s / 10, total });
            }
            sink(LibraryEvent::ScanFinished);
        });
    }

    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        let sink = self.sink.clone();
        let state = self.state.clone();
        thread::spawn(move || {
            let added: Vec<PathBuf> = {
                let Ok(st) = state.lock() else { return };
                roots.iter().filter(|r| !st.roots.contains(r)).cloned().collect()
            };
            let total = added.len() * 400;
            for s in 0..=8 {
                thread::sleep(Duration::from_millis(50));
                sink(LibraryEvent::Progress { done: total * s / 8, total });
            }
            let snapshot = {
                let Ok(mut st) = state.lock() else { return };
                st.items.retain(|it| roots.iter().any(|r| it.path.starts_with(r)));
                for root in &added {
                    let seed = root.to_string_lossy().bytes().fold(7u64, |h, b| mix64(h ^ b as u64));
                    let new = generate(400, std::slice::from_ref(root), st.next_id, seed);
                    st.next_id += new.len() as i64;
                    st.items.extend(new);
                }
                st.roots = roots;
                Arc::new(st.items.clone())
            };
            sink(LibraryEvent::Items(snapshot));
            sink(LibraryEvent::ScanFinished);
        });
    }

    pub fn forget(&self, path: PathBuf) {
        if let Ok(mut st) = self.state.lock() {
            st.items.retain(|it| it.path != path);
        }
        if let Some(items) = self.snapshot() {
            (self.sink)(LibraryEvent::Items(items));
        }
    }

    pub fn set_favorite(&self, path: PathBuf, favorite: bool) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(it) = st.items.iter_mut().find(|it| it.path == path) {
                it.favorite = favorite;
            }
        }
    }

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.settings.lock().ok()?.get(key).cloned()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        if let Ok(mut s) = self.settings.lock() {
            s.insert(key.to_string(), value.to_string());
        }
    }
}

// ---------------------------------------------------------------------------
// Thumbnails

struct Queue {
    stack: Vec<u64>,
    pending: HashSet<u64>,
    stop: bool,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
}

/// Stand-in for `gallery_win::ThumbnailService`: a LIFO worker pool that renders
/// gradient "photos" after a small artificial delay.
pub struct MockThumbs {
    shared: Arc<Shared>,
    size: Arc<AtomicU32>,
}

impl MockThumbs {
    pub fn new(size: u32, on_ready: ThumbSink) -> MockThumbs {
        let shared = Arc::new(Shared {
            q: Mutex::new(Queue { stack: Vec::new(), pending: HashSet::new(), stop: false }),
            cv: Condvar::new(),
        });
        let size_cell = Arc::new(AtomicU32::new(size));
        for w in 0..3 {
            let size_cell = size_cell.clone();
            let shared = shared.clone();
            let on_ready = on_ready.clone();
            let spawned = thread::Builder::new().name(format!("mock-thumb-{w}")).spawn(move || loop {
                let key = {
                    let Ok(mut q) = shared.q.lock() else { return };
                    loop {
                        if q.stop {
                            return;
                        }
                        if let Some(k) = q.stack.pop() {
                            break k;
                        }
                        q = match shared.cv.wait(q) {
                            Ok(q) => q,
                            Err(_) => return,
                        };
                    }
                };
                thread::sleep(Duration::from_millis(6 + mix64(key) % 28));
                let id = key as i64;
                let size = size_cell.load(Ordering::Relaxed);
                let a = aspect(id);
                let (w, h) = if a >= 1.0 { (size, (size as f32 / a) as u32) } else { ((size as f32 * a) as u32, size) };
                let img = render_art(id, w.max(1), h.max(1));
                if let Ok(mut q) = shared.q.lock() {
                    q.pending.remove(&key);
                }
                on_ready(key, Ok(img));
            });
            if let Err(e) = spawned {
                log::error!("mock thumbnail worker: {e}");
            }
        }
        MockThumbs { shared, size: size_cell }
    }

    pub fn set_size(&self, size: u32) {
        self.size.store(size, Ordering::Relaxed);
    }

    pub fn size(&self) -> u32 {
        self.size.load(Ordering::Relaxed)
    }

    pub fn request(&self, key: u64) {
        if let Ok(mut q) = self.shared.q.lock() {
            if q.pending.insert(key) {
                q.stack.push(key);
                self.shared.cv.notify_one();
            }
        }
    }

    pub fn clear_pending(&self) {
        if let Ok(mut q) = self.shared.q.lock() {
            q.stack.clear();
            q.pending.clear();
        }
    }
}

impl Drop for MockThumbs {
    fn drop(&mut self) {
        if let Ok(mut q) = self.shared.q.lock() {
            q.stop = true;
        }
        self.shared.cv.notify_all();
    }
}

/// Full-size "decode" for the viewer.
pub fn decode(id: i64, max_w: u32, max_h: u32) -> Result<Rgba> {
    thread::sleep(Duration::from_millis(120));
    let a = aspect(id);
    let (mw, mh) = (max_w.clamp(64, 2560) as f32, max_h.clamp(64, 2560) as f32);
    let (w, h) = if mw / mh > a { (mh * a, mh) } else { (mw, mw / a) };
    Ok(render_art(id, w as u32, h as u32))
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// A soft, photo-like abstract picture: sky gradient, a glowing "sun" and a
/// horizon. Resolution independent, so thumbnail and full view match.
pub fn render_art(id: i64, w: u32, h: u32) -> Rgba {
    let r = |k: u64| unit(mix64(id as u64 ^ k.wrapping_mul(0x9E37_79B9)));
    // Neighbouring ids (same "event") share a base hue.
    let event_hue = unit(mix64((id / 37) as u64 ^ 0xBEEF)) * 360.0;
    let hue = event_hue + (r(1) - 0.5) * 50.0;
    let sky_top = hsl(hue, 0.45 + r(2) * 0.25, 0.30 + r(3) * 0.25);
    let sky_bottom = hsl(hue + 25.0 + r(4) * 40.0, 0.55 + r(5) * 0.25, 0.60 + r(6) * 0.2);
    let glow = hsl(hue - 40.0 + r(7) * 30.0, 0.85, 0.85);
    let ground_a = hsl(hue + 150.0 + r(8) * 60.0, 0.30 + r(9) * 0.2, 0.18 + r(10) * 0.12);
    let ground_b = hsl(hue + 170.0 + r(8) * 60.0, 0.35, 0.08 + r(11) * 0.08);
    let (gx, gy) = (0.2 + r(12) * 0.6, 0.18 + r(13) * 0.35);
    let gr = 0.12 + r(14) * 0.22;
    let horizon = 0.55 + r(15) * 0.25;
    let tilt = (r(16) - 0.5) * 0.15;

    let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
    let aspect = w as f32 / h.max(1) as f32;
    for y in 0..h {
        let v = (y as f32 + 0.5) / h as f32;
        for x in 0..w {
            let u = (x as f32 + 0.5) / w as f32;
            let mut c = lerp3(sky_top, sky_bottom, smoothstep(0.0, horizon, v));
            let (dx, dy) = ((u - gx) * aspect, v - gy);
            let d2 = (dx * dx + dy * dy) / (gr * gr);
            let g = (-d2).exp();
            c = lerp3(c, glow, (g * 0.9).min(1.0));
            let line = horizon + tilt * (u - 0.5);
            let below = smoothstep(line - 0.004, line + 0.004, v);
            if below > 0.0 {
                let ground = lerp3(ground_a, ground_b, smoothstep(line, 1.0, v));
                // a faint reflection of the glow
                let refl = (-(((u - gx) * aspect).powi(2)) / (gr * gr * 0.6)).exp() * 0.25 * (1.0 - smoothstep(line, 1.0, v));
                c = lerp3(c, lerp3(ground, glow, refl), below);
            }
            let vig = 1.0 - 0.35 * ((u - 0.5).powi(2) + (v - 0.5).powi(2)) * 2.0;
            for ch in c {
                pixels.push(((ch * vig).clamp(0.0, 1.0) * 255.0) as u8);
            }
            pixels.push(255);
        }
    }
    Rgba { width: w, height: h, pixels }
}

// ---------------------------------------------------------------------------
// Timeline fallback (same contract as gallery_core::timeline, used in mock mode)

pub fn group_by_month(items: &[MediaItem], key: SortKey, filter: Filter) -> Vec<Section> {
    let mut v: Vec<(i64, usize)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| filter.accepts(it.kind))
        .map(|(i, it)| (it.sort_time(key), i))
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| items[a.1].path.cmp(&items[b.1].path)));
    let mut sections: Vec<Section> = Vec::new();
    let mut current: Option<(i32, u32)> = None;
    for (t, i) in v {
        let Some(dt) = Local.timestamp_opt(t, 0).single() else { continue };
        let ym = (dt.year(), dt.month());
        if current != Some(ym) {
            current = Some(ym);
            sections.push(Section { title: dt.format("%B %Y").to_string(), items: Vec::new() });
        }
        if let Some(s) = sections.last_mut() {
            s.items.push(i);
        }
    }
    sections
}

pub fn layout_rows(sections: &[Section], columns: usize) -> Vec<Row> {
    let columns = columns.max(1);
    let mut rows = Vec::with_capacity(sections.len() * 2 + sections.iter().map(|s| s.items.len()).sum::<usize>() / columns);
    for (si, s) in sections.iter().enumerate() {
        rows.push(Row::Header { title: s.title.clone(), count: s.items.len() });
        let mut start = 0;
        while start < s.items.len() {
            let len = columns.min(s.items.len() - start);
            rows.push(Row::Tiles { section: si, start, len });
            start += len;
        }
    }
    rows
}

/// Fake folder picker: offers a few plausible extra folders in turn.
pub fn pick_folder(existing: &[PathBuf]) -> Option<PathBuf> {
    thread::sleep(Duration::from_millis(150));
    [r"D:\Camera Uploads", r"D:\Photos\Phone backup", r"E:\Archive\Scans"]
        .iter()
        .map(PathBuf::from)
        .find(|p| !existing.iter().any(|e| e == p))
}

/// Mock "Open with" registration state (in memory only).
static OPEN_WITH_REGISTERED: AtomicBool = AtomicBool::new(false);

pub fn open_with_registered() -> bool {
    OPEN_WITH_REGISTERED.load(Ordering::SeqCst)
}

pub fn set_open_with_registered(on: bool) {
    log::info!("[mock] open-with registration: {on}");
    OPEN_WITH_REGISTERED.store(on, Ordering::SeqCst);
}

pub fn log_action(what: &str, path: &Path) -> Result<()> {
    log::info!("[mock] {what}: {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_set_size_affects_later_jobs() {
        let (tx, rx) = std::sync::mpsc::channel::<u32>();
        let tx = Mutex::new(tx);
        let thumbs = MockThumbs::new(64, Arc::new(move |_, r| {
            let r = r.unwrap();
            tx.lock().unwrap().send(r.width.max(r.height)).unwrap();
        }));
        thumbs.request(1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 64);
        thumbs.set_size(200);
        assert_eq!(thumbs.size(), 200);
        thumbs.request(2);
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 200);
    }

    #[test]
    fn mock_library_shape() {
        let items = generate(5000, &mock_roots(), 1, 1);
        assert_eq!(items.len(), 5000);
        let videos = items.iter().filter(|i| i.kind == MediaKind::Video).count();
        assert!(videos > 200 && videos < 700, "{videos}");
        let sections = group_by_month(&items, SortKey::Taken, Filter::All);
        assert!(sections.len() > 20);
        let total: usize = sections.iter().map(|s| s.items.len()).sum();
        assert_eq!(total, 5000);
        let rows = layout_rows(&sections, 7);
        assert!(matches!(rows[0], Row::Header { .. }));
    }
}
