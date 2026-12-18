//! Small helpers: formatting, colours, pixel buffers.

use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};
use gallery_win::Rgba;
use slint::{Rgba8Pixel, SharedPixelBuffer};

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Remember "now" as the start of the process (call first thing in `main`).
pub fn mark_start() {
    let _ = START.set(std::time::Instant::now());
}

/// Time since [`mark_start`] (for startup timing logs).
pub fn since_start() -> std::time::Duration {
    START.get().map(|t| t.elapsed()).unwrap_or_default()
}

/// `12345` -> `"12,345"`.
pub fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `"1 item"` / `"1,234 items"`.
pub fn items_label(n: usize) -> String {
    if n == 1 {
        "1 item".to_string()
    } else {
        format!("{} items", thousands(n))
    }
}

/// Video duration as `m:ss`, or `h:mm:ss` for long videos.
pub fn duration(ms: u64) -> String {
    let total = (ms + 500) / 1000;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// e.g. "Tuesday, December 3, 2026 at 14:32".
pub fn long_date(unix: i64) -> String {
    match Local.timestamp_opt(unix, 0).single() {
        Some(dt) => dt.format("%A, %B %-d, %Y at %H:%M").to_string(),
        None => String::new(),
    }
}

/// Human readable file size.
pub fn file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut unit = 0;
    while v >= 1024.0 && unit + 1 < UNITS.len() {
        v /= 1024.0;
        unit += 1;
    }
    if v >= 100.0 {
        format!("{:.0} {}", v, UNITS[unit])
    } else {
        format!("{:.1} {}", v, UNITS[unit])
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Display name of a root folder ("Pictures", "D:\").
pub fn folder_name(path: &Path) -> String {
    match path.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Where a subfolder sits, for the header subtitle: the folder names from its
/// root down to its parent joined with ` › ` (`"Pictures › Camera Roll"`). Long
/// trails keep the root and the parent and elide the middle. `None` for a root.
pub fn folder_trail(roots: &[PathBuf], path: &Path) -> Option<String> {
    let root = roots.iter().filter(|r| path.starts_with(r) && path != r.as_path()).max_by_key(|r| r.components().count())?;
    let mut parts = vec![folder_name(root)];
    if let Ok(rel) = path.strip_prefix(root) {
        let names: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        // Everything between the root and the folder itself.
        parts.extend(names[..names.len().saturating_sub(1)].iter().cloned());
    }
    if parts.len() > 3 {
        let last = parts.pop().unwrap_or_default();
        parts.truncate(1);
        parts.push("\u{2026}".to_string());
        parts.push(last);
    }
    Some(parts.join(" \u{203A} "))
}

/// Copy a decoded bitmap into a Slint pixel buffer. Rejects inconsistent sizes
/// instead of panicking.
pub fn to_pixel_buffer(img: &Rgba) -> anyhow::Result<SharedPixelBuffer<Rgba8Pixel>> {
    let expected = img.width as usize * img.height as usize * 4;
    if img.width == 0 || img.height == 0 || img.pixels.len() < expected {
        anyhow::bail!(
            "bad bitmap: {}x{} with {} bytes",
            img.width,
            img.height,
            img.pixels.len()
        );
    }
    Ok(SharedPixelBuffer::clone_from_slice(&img.pixels[..expected], img.width, img.height))
}

/// SplitMix64: tiny deterministic hash / RNG used for mock data and colours.
pub fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Uniform float in [0, 1) from a hash.
pub fn unit(h: u64) -> f32 {
    (h >> 40) as f32 / (1u64 << 24) as f32
}

/// HSL (h in degrees, s/l in 0..1) to linear-ish sRGB floats 0..1.
pub fn hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [r + m, g + m, b + m]
}

/// A muted placeholder colour for a tile, stable per item.
pub fn placeholder_color(id: i64, dark: bool) -> slint::Color {
    let h = mix64(id as u64);
    let hue = unit(h) * 360.0;
    let [r, g, b] = if dark {
        hsl(hue, 0.10, 0.17 + unit(mix64(h)) * 0.04)
    } else {
        hsl(hue, 0.12, 0.86 + unit(mix64(h)) * 0.04)
    };
    slint::Color::from_rgb_u8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
}

/// Longest edge (pixels) to request for grid thumbnails, given the tile width
/// in logical pixels and the window's scale factor. Tiles are square crops, so
/// a 3:2 photo needs 1.5x the tile's pixel width on its long edge to fill it
/// without upscaling. Rounded up to a multiple of 128 and kept in 256..=1024
/// (256 is what Explorer caches anyway).
pub fn thumb_px(tile_logical_px: f32, scale_factor: f32) -> u32 {
    let tile = if tile_logical_px.is_finite() { tile_logical_px.max(0.0) } else { 0.0 };
    let scale = if scale_factor.is_finite() { scale_factor.max(1.0) } else { 1.0 };
    let needed = (tile * scale * 1.5).ceil() as u32;
    (needed.div_ceil(128) * 128).clamp(256, 1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_px_rule() {
        assert_eq!(thumb_px(96.0, 1.0), 256); // floor
        assert_eq!(thumb_px(184.0, 1.0), 384); // 276 -> 384
        assert_eq!(thumb_px(320.0, 1.0), 512); // 480 -> 512
        assert_eq!(thumb_px(320.0, 1.5), 768); // 720 -> 768
        assert_eq!(thumb_px(320.0, 2.0), 1024); // 960 -> 1024
        assert_eq!(thumb_px(500.0, 2.0), 1024); // ceiling
        assert_eq!(thumb_px(256.0, 1.0), 384); // exactly 384 stays
        assert_eq!(thumb_px(f32::NAN, 0.0), 256);
    }

    #[test]
    fn formats() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(duration(65_000), "1:05");
        assert_eq!(duration(3_725_000), "1:02:05");
        assert_eq!(items_label(1), "1 item");
        assert_eq!(file_size(1536), "1.5 KB");
    }

    #[test]
    fn folder_trails() {
        let roots = vec![PathBuf::from("C:/Users/me/Pictures"), PathBuf::from("D:/Backup")];
        let trail = |p: &str| folder_trail(&roots, Path::new(p));
        assert_eq!(trail("C:/Users/me/Pictures"), None);
        assert_eq!(trail("C:/Users/me/Pictures/2022"), Some("Pictures".to_string()));
        assert_eq!(trail("C:/Users/me/Pictures/Camera Roll/2022"), Some("Pictures \u{203A} Camera Roll".to_string()));
        assert_eq!(trail("C:/Users/me/Pictures/a/b/c"), Some("Pictures \u{203A} a \u{203A} b".to_string()));
        assert_eq!(trail("C:/Users/me/Pictures/a/b/c/d"), Some("Pictures \u{203A} \u{2026} \u{203A} c".to_string()));
        assert_eq!(trail("E:/elsewhere"), None);
    }
}
