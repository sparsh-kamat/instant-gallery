//! Read-only smoke test / benchmark of `VideoPlayer` against real videos.
//!
//! `cargo run -p gallery-win --release --example player_probe -- [out_dir] [extra video paths...]`
//!
//! SILENT: every player is muted (and its volume set to 0) before playback
//! starts, and opened without autoplay. No windows are opened. Cloud-only
//! placeholders are skipped. Only reads media; writes BMP frames to `out_dir`
//! (default `%TEMP%\ig-player-out`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver};
use gallery_core::{MediaKind, MetadataProvider};
use gallery_win::*;

struct Logger;
impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.target().starts_with("gallery_win")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("    [{}] {}", r.level(), r.args());
        }
    }
    fn flush(&self) {}
}
static LOGGER: Logger = Logger;

// ---------------------------------------------------------------------------
// Process counters

fn cpu_time() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    Duration::from_nanos((t(k) + t(u)) * 100)
}

/// (working set, private bytes) in MB.
fn memory_mb() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut pmc = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe {
        let _ = GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb);
    }
    (pmc.WorkingSetSize as f64 / 1048576.0, pmc.PagefileUsage as f64 / 1048576.0)
}

// ---------------------------------------------------------------------------
// File discovery

const VIDEO_EXTS: &[&str] = &["mp4", "mov", "mkv", "m4v", "avi", "wmv", "webm", "3gp", "mts", "m2ts"];

fn walk(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            walk(&p, exts, out);
        } else if ft.is_file() {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if exts.contains(&ext.as_str()) {
                out.push(p);
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Info {
    path: PathBuf,
    size: u64,
    w: u32,
    h: u32,
    duration_ms: u64,
    fourcc: String,
    rotation: u32,
}

/// FourCC and rotation from the property system (read-only, no download).
fn codec_info(path: &Path) -> (String, u32) {
    use windows::core::HSTRING;
    use windows::Win32::Storage::EnhancedStorage::{PKEY_Video_FourCC, PKEY_Video_Orientation};
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreFromParsingName, GPS_DEFAULT};
    unsafe {
        let Ok(store) = SHGetPropertyStoreFromParsingName::<_, _, IPropertyStore>(&HSTRING::from(path), None, GPS_DEFAULT)
        else {
            return ("?".into(), 0);
        };
        let u32_of = |key| -> Option<u32> {
            let v = store.GetValue(key).ok()?;
            let a = &v.Anonymous.Anonymous;
            (a.vt.0 == 19).then(|| a.Anonymous.ulVal) // VT_UI4
        };
        let fourcc = u32_of(&PKEY_Video_FourCC)
            .map(|f| f.to_le_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '.' }).collect())
            .unwrap_or_else(|| "?".into());
        (fourcc, u32_of(&PKEY_Video_Orientation).unwrap_or(0))
    }
}

fn info(path: &Path) -> Info {
    let m = ShellMetadata.read(path, MediaKind::Video);
    let (fourcc, rotation) = codec_info(path);
    Info {
        path: path.to_path_buf(),
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        w: m.width.unwrap_or(0),
        h: m.height.unwrap_or(0),
        duration_ms: m.duration_ms.unwrap_or(0),
        fourcc,
        rotation,
    }
}

// ---------------------------------------------------------------------------
// One playback run

#[derive(Default)]
struct Consumed {
    times: Vec<Instant>,
    first: Option<Rgba>,
    last: Option<Rgba>,
}

struct Run {
    events: Receiver<(Instant, PlayerEvent)>,
    player: Arc<VideoPlayer>,
    consumed: Arc<Mutex<Consumed>>,
    stop: Arc<AtomicBool>,
    consumer: Option<std::thread::JoinHandle<()>>,
    t0: Instant,
    log: Vec<(Duration, PlayerEvent)>,
}

impl Run {
    fn open(path: &Path, max_w: u32, max_h: u32) -> Run {
        let (ev_tx, ev_rx) = unbounded();
        let (fr_tx, fr_rx) = unbounded::<()>();
        let t0 = Instant::now();
        let player = VideoPlayer::open(
            path,
            max_w,
            max_h,
            false,
            move || {
                let _ = fr_tx.send(());
            },
            move |e| {
                let _ = ev_tx.send((Instant::now(), e));
            },
        )
        .expect("open");
        // Silence first, then play: commands are applied in order.
        player.set_muted(true);
        player.set_volume(0.0);
        let player = Arc::new(player);
        let consumed = Arc::new(Mutex::new(Consumed::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let consumer = {
            let (player, consumed, stop) = (player.clone(), consumed.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if fr_rx.recv_timeout(Duration::from_millis(50)).is_err() {
                        continue;
                    }
                    if let Some(f) = player.take_frame() {
                        let mut c = consumed.lock().unwrap();
                        c.times.push(Instant::now());
                        if c.first.is_none() {
                            c.first = Some(f.clone());
                        }
                        c.last = Some(f);
                    }
                }
            })
        };
        Run { events: ev_rx, player, consumed, stop, consumer: Some(consumer), t0, log: Vec::new() }
    }

    fn pump(&mut self) {
        while let Ok((t, e)) = self.events.try_recv() {
            self.log.push((t - self.t0, e));
        }
    }

    /// Wait until `pred` matches an event logged at index >= `from`.
    fn wait_event(&mut self, from: usize, timeout: Duration, pred: impl Fn(&PlayerEvent) -> bool) -> Option<(Duration, PlayerEvent)> {
        let end = Instant::now() + timeout;
        loop {
            self.pump();
            if let Some(x) = self.log.iter().skip(from).find(|(_, e)| pred(e)) {
                return Some(x.clone());
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn frames(&self) -> usize {
        self.consumed.lock().unwrap().times.len()
    }

    fn wait_frames(&self, n: usize, timeout: Duration) -> Option<Instant> {
        let end = Instant::now() + timeout;
        loop {
            {
                let c = self.consumed.lock().unwrap();
                if c.times.len() >= n {
                    return Some(c.times[n - 1]);
                }
            }
            if Instant::now() >= end {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn close(mut self) -> Duration {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(c) = self.consumer.take() {
            c.join().unwrap();
        }
        let t = Instant::now();
        let Ok(p) = Arc::try_unwrap(self.player) else { panic!("player still shared") };
        drop(p);
        t.elapsed()
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn write_bmp(path: &Path, img: &Rgba) {
    let (w, h) = (img.width as usize, img.height as usize);
    let row = (w * 3).div_ceil(4) * 4;
    let size = 54 + row * h;
    let mut b = Vec::with_capacity(size);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&(size as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&54u32.to_le_bytes());
    b.extend_from_slice(&40u32.to_le_bytes());
    b.extend_from_slice(&(w as i32).to_le_bytes());
    b.extend_from_slice(&(-(h as i32)).to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 24]);
    for y in 0..h {
        for x in 0..w {
            let p = &img.pixels[(y * w + x) * 4..][..4];
            b.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        b.extend(std::iter::repeat_n(0u8, row - w * 3));
    }
    if let Err(e) = std::fs::write(path, b) {
        println!("  !! writing {}: {e}", path.display());
    }
}

/// Mean absolute difference per channel between two same-sized frames.
fn frame_diff(a: &Rgba, b: &Rgba) -> f64 {
    if a.width != b.width || a.height != b.height {
        return f64::NAN;
    }
    let s: u64 = a.pixels.iter().zip(&b.pixels).map(|(x, y)| x.abs_diff(*y) as u64).sum();
    s as f64 / a.pixels.len().max(1) as f64
}

/// Fraction of non-black pixels (sanity check that we did not get an empty frame).
fn non_black(img: &Rgba) -> f64 {
    let n = img.pixels.as_chunks::<4>().0.iter().filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 30).count();
    n as f64 / (img.pixels.len() / 4).max(1) as f64
}

struct Summary {
    label: String,
    line: String,
}

fn probe_file(label: &str, inf: &Info, max_w: u32, max_h: u32, play: Duration, out: &Path) -> Summary {
    println!(
        "\n== {label}: {} ({:.1} MB, {}x{}, rot {}, {} ms, fourcc {})",
        inf.path.display(),
        inf.size as f64 / 1048576.0,
        inf.w,
        inf.h,
        inf.rotation,
        inf.duration_ms,
        inf.fourcc
    );
    let cpu0 = cpu_time();
    let mut run = Run::open(&inf.path, max_w, max_h);
    run.player.play();
    let loaded = run.wait_event(0, Duration::from_secs(15), |e| matches!(e, PlayerEvent::Loaded { .. } | PlayerEvent::Error(_)));
    let mut line = String::new();
    let Some((t_loaded, ev)) = loaded else {
        println!("  !! no Loaded/Error within 15 s");
        run.close();
        return Summary { label: label.into(), line: "TIMEOUT waiting for Loaded".into() };
    };
    if let PlayerEvent::Error(e) = &ev {
        println!("  Error after {:.0} ms: {e}", ms(t_loaded));
        let d = run.close();
        println!("  drop: {:.1} ms", ms(d));
        return Summary { label: label.into(), line: format!("ERROR: {e}") };
    }
    println!("  Loaded after {:.0} ms: {ev:?}", ms(t_loaded));
    let PlayerEvent::Loaded { duration_ms, width, height } = ev else { unreachable!() };

    let Some(t_first) = run.wait_frames(1, Duration::from_secs(10)) else {
        run.pump();
        println!("  !! no frame within 10 s; events: {:?}", run.log);
        run.close();
        return Summary { label: label.into(), line: "NO FRAME".into() };
    };
    let first_ms = ms(t_first - run.t0);
    let (first, fsize) = {
        let c = run.consumed.lock().unwrap();
        let f = c.first.clone().unwrap();
        let s = (f.width, f.height);
        (f, s)
    };
    println!("  first frame after {first_ms:.0} ms, {}x{}, {:.0}% non-black", fsize.0, fsize.1, non_black(&first) * 100.0);
    write_bmp(&out.join(format!("{label}-first.bmp")), &first);

    // Play for `play`, counting frames taken by the consumer.
    let rb0 = run.player.readback_stats();
    let cpu_a = cpu_time();
    let n0 = run.frames();
    let ta = Instant::now();
    std::thread::sleep(play);
    let n1 = run.frames();
    let wall = ta.elapsed();
    let cpu_b = cpu_time();
    let rb1 = run.player.readback_stats();
    let fps = (n1 - n0) as f64 / wall.as_secs_f64();
    let rb_frames = rb1.0 - rb0.0;
    let rb_ms = ms(rb1.1 - rb0.1) / rb_frames.max(1) as f64;
    let cv_ms = ms(rb1.2 - rb0.2) / rb_frames.max(1) as f64;
    let cpu_pct = (cpu_b - cpu_a).as_secs_f64() / wall.as_secs_f64() * 100.0;
    run.pump();
    let positions = run.log.iter().filter(|(_, e)| matches!(e, PlayerEvent::Position { .. })).count();
    println!(
        "  playing {:.1}s: {} frames taken = {fps:.1} fps; readback {rb_frames} frames, {rb_ms:.2} ms/frame (CPU convert {cv_ms:.2}); process CPU {cpu_pct:.0}% of one core; {positions} Position events",
        wall.as_secs_f64(),
        n1 - n0
    );
    println!("  is_playing = {}", run.player.is_playing());

    // Pause, then seek to 50% while paused.
    let from = run.log.len();
    run.player.pause();
    let paused = run.wait_event(from, Duration::from_secs(3), |e| matches!(e, PlayerEvent::Paused));
    println!("  paused: {:?}, is_playing = {}", paused.as_ref().map(|(t, _)| format!("{:.0} ms", ms(*t))), run.player.is_playing());
    std::thread::sleep(Duration::from_millis(300));
    let before = run.consumed.lock().unwrap().last.clone();
    let nb = run.frames();
    let target = duration_ms / 2;
    let from = run.log.len();
    let ts = Instant::now();
    run.player.seek(target);
    let got = run.wait_frames(nb + 1, Duration::from_secs(2));
    let seek_frame_ms = got.map(|t| ms(t - ts));
    let pos = run.wait_event(from, Duration::from_secs(2), |e| matches!(e, PlayerEvent::Position { .. }));
    // Let a possibly better frame land, then grab the latest.
    std::thread::sleep(Duration::from_millis(200));
    let after = run.consumed.lock().unwrap().last.clone();
    let seek_frames = run.frames() - nb;
    let diff = match (&before, &after) {
        (Some(a), Some(b)) => frame_diff(a, b),
        _ => f64::NAN,
    };
    println!(
        "  seek to {target} ms while paused: frame after {} ({seek_frames} frames), Position {:?} after {}, diff vs pre-seek {diff:.1}",
        seek_frame_ms.map(|v| format!("{v:.0} ms")).unwrap_or("NONE".into()),
        pos.as_ref().map(|(_, e)| e.clone()),
        pos.as_ref().map(|(t, _)| format!("{:.0} ms", ms(*t - (ts - run.t0)))).unwrap_or("-".into()),
    );
    if let Some(a) = &after {
        write_bmp(&out.join(format!("{label}-seek50.bmp")), a);
    }
    // Resize while paused: the current frame must come again at the new size.
    let nb = run.frames();
    let ts = Instant::now();
    run.player.set_output_size(640, 360);
    let got = run.wait_frames(nb + 1, Duration::from_secs(1));
    let resized = run.consumed.lock().unwrap().last.as_ref().map(|f| (f.width, f.height));
    println!(
        "  resize to 640x360 while paused: frame after {} -> {:?}",
        got.map(|t| format!("{:.0} ms", ms(t - ts))).unwrap_or("NONE".into()),
        resized
    );
    run.pump();
    let others: Vec<String> = run
        .log
        .iter()
        .filter(|(_, e)| !matches!(e, PlayerEvent::Position { .. }))
        .map(|(t, e)| format!("{:.0}:{e:?}", ms(*t)))
        .collect();
    println!("  events: {}", others.join(", "));
    let d = run.close();
    let total_cpu = cpu_time() - cpu0;
    println!("  drop: {:.1} ms; total CPU for this file {:.0} ms", ms(d), ms(total_cpu));
    line.push_str(&format!(
        "loaded {:.0} ms | first frame {first_ms:.0} ms | {fps:.1} fps | {}x{} | readback {rb_ms:.2} ms (convert {cv_ms:.2}) | CPU {cpu_pct:.0}% | Loaded{{{duration_ms} ms, {width}x{height}}} | seek frame {} | Position {}",
        ms(t_loaded),
        fsize.0,
        fsize.1,
        seek_frame_ms.map(|v| format!("{v:.0} ms")).unwrap_or("NONE".into()),
        if pos.is_some() { "ok" } else { "MISSING" },
    ));
    Summary { label: label.into(), line }
}

fn main() {
    log::set_logger(&LOGGER).ok();
    log::set_max_level(if std::env::var_os("IG_LOG").is_some() { log::LevelFilter::Debug } else { log::LevelFilter::Warn });
    let mut args = std::env::args().skip(1);
    let out = args.next().map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("ig-player-out"));
    let extra: Vec<PathBuf> = args.map(PathBuf::from).collect();
    std::fs::create_dir_all(&out).expect("out dir");
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }

    let home = PathBuf::from(std::env::var_os("USERPROFILE").expect("USERPROFILE"));
    let mut files = Vec::new();
    walk(&home.join("Videos"), VIDEO_EXTS, &mut files);
    walk(&home.join("Pictures"), VIDEO_EXTS, &mut files);
    let total = files.len();
    files.retain(|p| !is_cloud_placeholder(p));
    println!("{total} videos found, {} local (placeholders skipped)", files.len());
    let t = Instant::now();
    let infos: Vec<Info> = files.iter().map(|p| info(p)).collect();
    println!("metadata for {} files in {:.1}s", infos.len(), t.elapsed().as_secs_f64());

    let ext = |i: &Info| i.path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let is_h264 = |i: &Info| matches!(i.fourcc.to_ascii_lowercase().as_str(), "h264" | "avc1" | "x264");
    let is_hevc = |i: &Info| matches!(i.fourcc.to_ascii_lowercase().as_str(), "hevc" | "hvc1" | "hev1");
    let portrait = |i: &Info| i.h > i.w;
    let mut picks: Vec<(&str, Info)> = Vec::new();
    let pick = |label: &'static str, f: &dyn Fn(&Info) -> bool, picks: &mut Vec<(&str, Info)>| {
        if let Some(i) = infos.iter().filter(|i| f(i) && !picks.iter().any(|(_, p)| p.path == i.path)).max_by_key(|i| i.w as u64 * i.h as u64 * 1000 + i.size.min(999)) {
            picks.push((label, i.clone()));
        } else {
            println!("(no file for {label})");
        }
    };
    pick("mp4-h264", &|i| ext(i) == "mp4" && is_h264(i) && i.w >= 1280 && !portrait(i), &mut picks);
    pick("mkv", &|i| ext(i) == "mkv" && i.size > 5_000_000, &mut picks);
    pick("mov-hevc", &|i| ext(i) == "mov" && is_hevc(i) && !portrait(i), &mut picks);
    pick("portrait", &|i| portrait(i) && (i.rotation == 90 || i.rotation == 270), &mut picks);
    pick("mov-h264", &|i| ext(i) == "mov" && is_h264(i), &mut picks);
    if let Some(i) = infos.iter().filter(|i| !picks.iter().any(|(_, p)| p.path == i.path)).max_by_key(|i| i.duration_ms) {
        picks.push(("longest", i.clone()));
    }
    for (n, p) in extra.iter().enumerate() {
        picks.push((["extra1", "extra2", "extra3", "extra4"][n.min(3)], info(p)));
    }
    let mut fourccs: std::collections::BTreeMap<String, usize> = Default::default();
    for i in &infos {
        *fourccs.entry(format!("{}/{}", ext(i), i.fourcc)).or_default() += 1;
    }
    println!("container/fourcc counts: {fourccs:?}");

    let mut summaries = Vec::new();
    for (label, inf) in &picks {
        summaries.push(probe_file(label, inf, 1280, 720, Duration::from_secs(3), &out));
    }

    // Readback cost at 1080p output.
    println!("\n== readback at 1920x1080");
    for (label, inf) in picks.iter().filter(|(_, i)| i.w.max(i.h) >= 1920).take(3) {
        let run = Run::open(&inf.path, 1920, 1080);
        run.player.play();
        if run.wait_frames(1, Duration::from_secs(10)).is_none() {
            println!("  {label}: no frame");
            run.close();
            continue;
        }
        let rb0 = run.player.readback_stats();
        let n0 = run.frames();
        let ta = Instant::now();
        let cpu_a = cpu_time();
        std::thread::sleep(Duration::from_secs(2));
        let cpu_pct = (cpu_time() - cpu_a).as_secs_f64() / ta.elapsed().as_secs_f64() * 100.0;
        let rb1 = run.player.readback_stats();
        let n1 = run.frames();
        let size = run.consumed.lock().unwrap().last.as_ref().map(|f| (f.width, f.height));
        let n = rb1.0 - rb0.0;
        println!(
            "  {label}: {:?}, {:.1} fps taken, readback {:.2} ms/frame (CPU convert {:.2}) over {n} frames, process CPU {cpu_pct:.0}%",
            size,
            (n1 - n0) as f64 / ta.elapsed().as_secs_f64(),
            ms(rb1.1 - rb0.1) / n.max(1) as f64,
            ms(rb1.2 - rb0.2) / n.max(1) as f64
        );
        run.close();
    }

    // A photo must give an Error, not a hang or a panic.
    println!("\n== non-video file");
    let mut jpgs = Vec::new();
    walk(&home.join("Pictures"), &["jpg", "jpeg"], &mut jpgs);
    if let Some(jpg) = jpgs.iter().find(|p| !is_cloud_placeholder(p)) {
        let mut run = Run::open(jpg, 1280, 720);
        run.player.play();
        let r = run.wait_event(0, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Error(_) | PlayerEvent::Loaded { .. }));
        println!("  {}: {:?} after {}", jpg.display(), r.as_ref().map(|x| &x.1), r.as_ref().map(|x| format!("{:.0} ms", ms(x.0))).unwrap_or("TIMEOUT".into()));
        let d = run.close();
        println!("  drop: {:.1} ms", ms(d));
    }
    let mut run = Run::open(Path::new(r"C:\nope\missing-ig-test.mp4"), 1280, 720);
    let r = run.wait_event(0, Duration::from_secs(10), |e| matches!(e, PlayerEvent::Error(_)));
    println!("  missing file: {:?}", r.map(|x| x.1));
    run.close();

    // Open + drop in a loop: no leak, no hang.
    println!("\n== open/drop x20");
    if let Some((_, inf)) = picks.first() {
        let cycle = |i: usize| {
            let run = Run::open(&inf.path, 1280, 720);
            if i.is_multiple_of(2) {
                run.player.play();
            }
            let ok = run.wait_frames(1, Duration::from_secs(5)).is_some();
            let d = run.close();
            (ok, d)
        };
        // Warm up (first device / MF init), then measure.
        for i in 0..3 {
            cycle(i);
        }
        for batch in 0..3 {
            let m0 = memory_mb();
            let t = Instant::now();
            let mut ok = 0;
            let mut max_drop = Duration::ZERO;
            for i in 0..20 {
                let (o, d) = cycle(i);
                ok += o as usize;
                max_drop = max_drop.max(d);
            }
            let m1 = memory_mb();
            println!(
                "  batch {batch}: 20 cycles in {:.1}s ({ok} got a frame), max drop {:.1} ms; working set {:.1} -> {:.1} MB, private {:.1} -> {:.1} MB",
                t.elapsed().as_secs_f64(),
                ms(max_drop),
                m0.0,
                m1.0,
                m0.1,
                m1.1
            );
        }
    }

    println!("\n== summary (1280x720 output)");
    for s in &summaries {
        println!("  {:<9} {}", s.label, s.line);
    }
    println!("frames written to {}", out.display());
}
