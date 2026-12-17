//! Read-only benchmark / smoke test of gallery-win against real folders.
//!
//! `cargo run -p gallery-win --example probe --release -- [out_dir]`
//!
//! Only reads media files; writes a few thumbnails (BMP) into `out_dir`
//! (default: `%TEMP%\ig-probe-out`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use gallery_core::{MediaKind, MetadataProvider, PHOTO_EXTS, VIDEO_EXTS};
use gallery_win::*;

fn kind_of(p: &Path) -> Option<MediaKind> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    if PHOTO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Photo)
    } else if VIDEO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

fn walk(dir: &Path, out: &mut Vec<(PathBuf, MediaKind)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            walk(&p, out);
        } else if ft.is_file() {
            if let Some(k) = kind_of(&p) {
                out.push((p, k));
            }
        }
    }
}

/// Every n-th element so the sample spreads over the whole library.
fn spread<T: Clone>(v: &[T], n: usize, offset: usize) -> Vec<T> {
    if v.is_empty() || n == 0 {
        return Vec::new();
    }
    let step = (v.len() / n).max(1);
    v.iter().skip(offset % step).step_by(step).take(n).cloned().collect()
}

fn write_bmp(path: &Path, img: &Rgba) -> std::io::Result<()> {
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
            // Composite over mid grey so transparency is visible.
            let a = p[3] as u32;
            let c = |v: u8| ((v as u32 * a + 128 * (255 - a)) / 255) as u8;
            b.extend_from_slice(&[c(p[2]), c(p[1]), c(p[0])]);
        }
        b.extend(std::iter::repeat_n(0u8, row - w * 3));
    }
    std::fs::write(path, b)
}

fn rate(n: usize, d: Duration) -> String {
    format!("{n} in {:.2}s = {:.1}/s ({:.1} ms each)", d.as_secs_f64(), n as f64 / d.as_secs_f64(), d.as_secs_f64() * 1000.0 / n.max(1) as f64)
}

fn thumbs_single(label: &str, items: &[PathBuf]) -> Vec<(PathBuf, anyhow::Result<Rgba>)> {
    let t = Instant::now();
    let res: Vec<_> = items.iter().map(|p| (p.clone(), shell_thumbnail(p, 256))).collect();
    let d = t.elapsed();
    let errs = res.iter().filter(|r| r.1.is_err()).count();
    println!("  {label:<34} {}  errors: {errs}", rate(items.len(), d));
    res
}

fn thumbs_pooled(label: &str, items: &[PathBuf], workers: Option<usize>) {
    let (tx, rx) = mpsc::channel::<(u64, bool)>();
    let tx = Mutex::new(tx);
    let cb = move |k: u64, r: anyhow::Result<Rgba>| {
        let _ = tx.lock().unwrap().send((k, r.is_ok()));
    };
    let svc = match workers {
        Some(n) => ThumbnailService::with_workers(256, n, cb),
        None => ThumbnailService::new(256, cb),
    };
    let t = Instant::now();
    for (i, p) in items.iter().enumerate() {
        svc.request(i as u64, p.clone());
    }
    let mut ok = 0;
    for _ in 0..items.len() {
        if rx.recv_timeout(Duration::from_secs(60)).map(|r| r.1).unwrap_or(false) {
            ok += 1;
        }
    }
    let d = t.elapsed();
    println!("  {label:<34} {}  errors: {}", rate(items.len(), d), items.len() - ok);
    drop(svc);
}

fn main() {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("ig-probe-out"));
    std::fs::create_dir_all(&out_dir).expect("creating out dir");

    println!("== environment");
    let folders = default_media_folders();
    println!("  default_media_folders: {folders:?}");
    println!("  system_prefers_dark:   {}", system_prefers_dark());
    println!("  default thumbnail workers: min(8, cores/2) >= 2, cores = {:?}", std::thread::available_parallelism());

    let t = Instant::now();
    let mut all = Vec::new();
    for f in &folders {
        walk(f, &mut all);
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let walked = all.len();
    // macOS AppleDouble "._name" files are not media; cloud-only placeholders
    // must not be read (that would download them), so both are left out.
    let apple_double = all.iter().filter(|x| x.0.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._"))).count();
    all.retain(|x| !x.0.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._")));
    let placeholders: Vec<PathBuf> = all.iter().filter(|x| is_cloud_placeholder(&x.0)).map(|x| x.0.clone()).collect();
    all.retain(|x| !placeholders.contains(&x.0));
    let photos: Vec<PathBuf> = all.iter().filter(|x| x.1 == MediaKind::Photo).map(|x| x.0.clone()).collect();
    let videos: Vec<PathBuf> = all.iter().filter(|x| x.1 == MediaKind::Video).map(|x| x.0.clone()).collect();
    println!(
        "  walked {walked} media-named files in {:.2}s: {} local photos, {} local videos, {apple_double} AppleDouble '._' files, {} cloud-only placeholders (skipped)",
        t.elapsed().as_secs_f64(),
        photos.len(),
        videos.len(),
        placeholders.len()
    );
    let mut ext_count: HashMap<String, usize> = HashMap::new();
    for (p, _) in &all {
        *ext_count.entry(p.extension().unwrap().to_string_lossy().to_lowercase()).or_default() += 1;
    }
    let mut ec: Vec<_> = ext_count.into_iter().collect();
    ec.sort_by_key(|a| std::cmp::Reverse(a.1));
    println!("  extensions: {ec:?}");

    // ---------------------------------------------------------------- thumbnails
    println!("\n== shell_thumbnail @256");
    let set_a = spread(&photos, 200, 10);
    let set_b = spread(&photos, 200, 11);
    let set_c = spread(&photos, 200, 12);
    let res_a = thumbs_single("photos A, single-thread (1st)", &set_a);
    thumbs_single("photos A, single-thread (2nd)", &set_a);
    thumbs_pooled("photos B, ThumbnailService (1st)", &set_b, None);
    thumbs_pooled("photos B, ThumbnailService (2nd)", &set_b, None);
    thumbs_pooled("photos C, 8 workers (1st)", &set_c, Some(8));
    let res_v = thumbs_single("videos, single-thread (1st)", &videos);
    thumbs_single("videos, single-thread (2nd)", &videos);
    thumbs_pooled("videos, ThumbnailService (3rd)", &videos, None);

    let mut dims: HashMap<(u32, u32), usize> = HashMap::new();
    for (_, r) in res_a.iter().chain(res_v.iter()) {
        if let Ok(img) = r {
            *dims.entry((img.width, img.height)).or_default() += 1;
        }
    }
    let mut dv: Vec<_> = dims.into_iter().collect();
    dv.sort_by_key(|a| std::cmp::Reverse(a.1));
    println!("  result sizes (top): {:?}", &dv[..dv.len().min(8)]);
    for (p, r) in res_a.iter().chain(res_v.iter()).filter(|r| r.1.is_err()).take(15) {
        if let Err(e) = r {
            println!("  ERR {}: {e:#}", p.display());
        }
    }
    let sync_root_videos: Vec<_> = res_v.iter().filter(|r| r.0.to_string_lossy().contains("iCloud Photos")).collect();
    println!(
        "  videos inside the iCloud sync root: {} ok / {} (shell alone fails with WTS_E_NOSTORAGEPROVIDERTHUMBNAILHANDLER)",
        sync_root_videos.iter().filter(|r| r.1.is_ok()).count(),
        sync_root_videos.len()
    );
    // Raw shell output size with and without BIGGERSIZEOK.
    for p in set_a.iter().take(3).chain(videos.iter().take(2)) {
        let big = shell_thumbnail_raw(p, 256, true).map(|i| (i.width, i.height));
        let exact = shell_thumbnail_raw(p, 256, false).map(|i| (i.width, i.height));
        println!("  raw {}: BIGGERSIZEOK {:?}, exact {:?}", p.file_name().unwrap().to_string_lossy(), big.ok(), exact.ok());
    }
    let t = Instant::now();
    for p in &set_a {
        let _ = shell_thumbnail_raw(p, 256, false);
    }
    println!("  photos A without BIGGERSIZEOK (warm): {}", rate(set_a.len(), t.elapsed()));

    // Alpha check: how many opaque vs translucent thumbnails.
    let translucent = res_a.iter().filter_map(|r| r.1.as_ref().ok()).filter(|i| i.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 255)).count();
    println!("  photo thumbnails with any non-opaque pixel: {translucent}");

    for (i, (p, r)) in res_a.iter().take(6).chain(res_v.iter().take(6)).chain(sync_root_videos.iter().copied().take(3)).enumerate() {
        if let Ok(img) = r {
            let name = format!("{i:02}_{}.bmp", p.file_stem().unwrap().to_string_lossy());
            let _ = write_bmp(&out_dir.join(name), img);
        }
    }
    println!("  wrote sample thumbnails to {}", out_dir.display());

    // ---------------------------------------------------------------- metadata
    println!("\n== ShellMetadata");
    let mut meta_set: Vec<(PathBuf, MediaKind)> = spread(&photos, 500usize.saturating_sub(videos.len().min(100)), 3)
        .into_iter()
        .map(|p| (p, MediaKind::Photo))
        .collect();
    meta_set.extend(videos.iter().take(100).map(|p| (p.clone(), MediaKind::Video)));
    // Cold pass with the default strategy.
    let t = Instant::now();
    let first: Vec<_> = meta_set.iter().map(|(p, k)| ShellMetadata.read(p, *k)).collect();
    println!("  default (cold)            {}", rate(meta_set.len(), t.elapsed()));
    for mode in [StoreMode::Direct, StoreMode::ItemDefault, StoreMode::ItemForKeys, StoreMode::ItemFast] {
        let t = Instant::now();
        let res: Vec<_> = meta_set.iter().map(|(p, k)| read_metadata_with(p, *k, mode)).collect();
        let d = t.elapsed();
        let taken = res.iter().filter(|m| m.taken.is_some()).count();
        let dims = res.iter().filter(|m| m.width.is_some()).count();
        let dur = res.iter().filter(|m| m.duration_ms.is_some()).count();
        let same = res.iter().zip(&first).filter(|(a, b)| a == b).count();
        println!("  {:<24}  {}  taken {taken} dims {dims} duration {dur} (same as default: {same})", format!("{mode:?}"), rate(res.len(), d));
    }
    // Parallel throughput (as the core library would use it from rayon).
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let t = Instant::now();
    std::thread::scope(|s| {
        for chunk in meta_set.chunks(meta_set.len().div_ceil(threads)) {
            s.spawn(move || {
                for (p, k) in chunk {
                    let _ = ShellMetadata.read(p, *k);
                }
            });
        }
    });
    println!("  default, {threads} threads        {}", rate(meta_set.len(), t.elapsed()));
    let photo_taken = first.iter().zip(&meta_set).filter(|(m, (_, k))| *k == MediaKind::Photo && m.taken.is_some()).count();
    let n_photos = meta_set.iter().filter(|x| x.1 == MediaKind::Photo).count();
    let vid_taken = first.iter().zip(&meta_set).filter(|(m, (_, k))| *k == MediaKind::Video && m.taken.is_some()).count();
    println!("  coverage: photos with date taken {photo_taken}/{n_photos}, videos with media created {vid_taken}/{}", meta_set.len() - n_photos);
    for (m, (p, _)) in first.iter().zip(&meta_set).step_by((meta_set.len() / 6).max(1)).chain(first.iter().zip(&meta_set).rev().take(3)) {
        println!("  {:?} <- {}", m, p.file_name().unwrap().to_string_lossy());
    }
    let missing: Vec<_> = first.iter().zip(&meta_set).filter(|(m, _)| m.width.is_none()).take(5).collect();
    for (_, (p, _)) in missing {
        println!("  no dims: {}", p.display());
    }
    // Cloud-only photos: the property system must not download them.
    let ph: Vec<PathBuf> = placeholders.iter().filter(|p| kind_of(p) == Some(MediaKind::Photo)).take(20).cloned().collect();
    let t = Instant::now();
    let with_date = ph.iter().filter(|p| ShellMetadata.read(p, MediaKind::Photo).taken.is_some()).count();
    let still = ph.iter().filter(|p| is_cloud_placeholder(p)).count();
    println!(
        "  cloud-only photos: {} read in {:.0} ms, {with_date} with date, still cloud-only afterwards: {still}/{}",
        ph.len(),
        t.elapsed().as_secs_f64() * 1000.0,
        ph.len()
    );

    // ---------------------------------------------------------------- decode
    println!("\n== decode_image 1920x1080");
    let mut picks: Vec<(PathBuf, u16)> = Vec::new();
    let mut seen_orient: HashMap<u16, usize> = HashMap::new();
    for p in spread(&photos, 400, 4) {
        let o = exif_orientation(&p).unwrap_or(0);
        *seen_orient.entry(o).or_default() += 1;
        if o > 1 && picks.iter().filter(|x| x.1 > 1).count() < 2 {
            picks.push((p, o));
        }
    }
    println!("  orientation histogram over 400 photos (0 = none): {seen_orient:?}");
    for p in spread(&photos, 50, 5) {
        if picks.len() >= 5 {
            break;
        }
        let o = exif_orientation(&p).unwrap_or(0);
        if !picks.iter().any(|x| x.0 == p) {
            picks.push((p, o));
        }
    }
    for (i, (p, o)) in picks.iter().enumerate() {
        let meta = ShellMetadata.read(p, MediaKind::Photo);
        let t = Instant::now();
        let r = decode_image(p, 1920, 1080);
        let d = t.elapsed();
        match r {
            Ok(img) => {
                let fits = img.width <= 1920 && img.height <= 1080;
                let aspect_ok = match (meta.width, meta.height) {
                    (Some(w), Some(h)) => {
                        let a = w as f64 / h as f64;
                        let b = img.width as f64 / img.height as f64;
                        (a - b).abs() / a < 0.02
                    }
                    _ => true,
                };
                println!(
                    "  {:>6.1} ms  {}x{} (orientation {o}, shell dims {:?}x{:?}, fits {fits}, aspect matches {aspect_ok})  {}",
                    d.as_secs_f64() * 1000.0,
                    img.width,
                    img.height,
                    meta.width,
                    meta.height,
                    p.file_name().unwrap().to_string_lossy()
                );
                let small = fit_within(img, 512);
                let _ = write_bmp(&out_dir.join(format!("decode_{i}_o{o}.bmp")), &small);
            }
            Err(e) => println!("  ERR {}: {e:#}", p.display()),
        }
    }
    println!("\ndone");
}
