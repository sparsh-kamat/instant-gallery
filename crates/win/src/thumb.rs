//! Shell thumbnails (`IShellItemImageFactory`) and HBITMAP -> RGBA conversion.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{anyhow, bail, Context, Result};
use windows::core::{w, Interface, GUID, HSTRING, IUnknown, PCWSTR, PWSTR};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CLSCTX_INPROC_SERVER, STGM_READ, STGM_SHARE_DENY_NONE,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, IInitializeWithItem, IShellItem, IShellItemImageFactory, IThumbnailProvider,
    SHCreateItemFromParsingName, SHCreateStreamOnFileEx, ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, SIIGBF,
    SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY, WTSAT_RGB, WTS_ALPHATYPE,
};

use crate::com::{ensure_com, hstring, is_cloud_placeholder};
use crate::Rgba;

/// See [`crate::shell_thumbnail`].
pub(crate) fn shell_thumbnail(path: &Path, size: u32) -> Result<Rgba> {
    ensure_com();
    let size = size.clamp(1, 4096);
    let shell_err = match shell_image(path, size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK) {
        Ok(img) => return Ok(fit_within(img, size)),
        Err(e) => e,
    };
    // Never read the content of a cloud-only file: that would download it.
    if is_cloud_placeholder(path) {
        return Err(shell_err.context("cloud-only file without a cached thumbnail"));
    }
    // The shell refuses to extract thumbnails itself inside sync roots whose
    // provider has no thumbnail handler (iCloud: WTS_E_NOSTORAGEPROVIDERTHUMBNAILHANDLER),
    // even for files that are fully local. Run the registered handler directly.
    let provider_err = match provider_thumbnail(path, size) {
        Ok(img) => return Ok(fit_within(img, size)),
        Err(e) => e,
    };
    if is_photo(path) {
        return crate::wic::decode_image(path, size, size).with_context(|| {
            format!("shell: {shell_err:#}; handler: {provider_err:#}; WIC fallback failed too")
        });
    }
    Err(shell_err.context(format!("handler fallback: {provider_err:#}")))
}

/// Run the file type's registered `IThumbnailProvider` in-process.
fn provider_thumbnail(path: &Path, size: u32) -> Result<Rgba> {
    let clsid = thumbnail_handler_clsid(path).ok_or_else(|| anyhow!("no thumbnail handler registered"))?;
    unsafe {
        let unk: IUnknown = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER)?;
        let name = hstring(path);
        let mode = STGM_READ.0 | STGM_SHARE_DENY_NONE.0;
        let initialised = if let Ok(init) = unk.cast::<IInitializeWithStream>() {
            let stream = SHCreateStreamOnFileEx(&name, mode, 0, false, None)?;
            init.Initialize(&stream, STGM_READ.0)
        } else if let Ok(init) = unk.cast::<IInitializeWithItem>() {
            let item: IShellItem = SHCreateItemFromParsingName(&name, None)?;
            init.Initialize(&item, STGM_READ.0)
        } else if let Ok(init) = unk.cast::<IInitializeWithFile>() {
            init.Initialize(&name, STGM_READ.0)
        } else {
            bail!("thumbnail handler has no supported IInitializeWith* interface");
        };
        initialised.context("initialising thumbnail handler")?;
        let provider: IThumbnailProvider = unk.cast()?;
        let mut hbm = HBITMAP::default();
        let mut alpha = WTS_ALPHATYPE::default();
        provider.GetThumbnail(size, &mut hbm, &mut alpha).context("IThumbnailProvider::GetThumbnail")?;
        let result = hbitmap_to_rgba(hbm);
        let _ = DeleteObject(hbm.into());
        let mut img = result?;
        if alpha == WTSAT_RGB {
            for p in img.pixels.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
        }
        Ok(img)
    }
}

/// CLSID of the thumbnail handler registered for the file's extension (cached).
fn thumbnail_handler_clsid(path: &Path) -> Option<GUID> {
    static CACHE: Mutex<Option<HashMap<String, Option<GUID>>>> = Mutex::new(None);
    let ext = format!(".{}", path.extension()?.to_str()?.to_ascii_lowercase());
    if let Some(hit) = CACHE.lock().ok()?.get_or_insert_with(HashMap::new).get(&ext) {
        return *hit;
    }
    let clsid = unsafe {
        let ext_w = HSTRING::from(ext.as_str());
        let mut buf = [0u16; 64];
        let mut len = buf.len() as u32;
        let hr = AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_SHELLEXTENSION,
            &ext_w,
            w!("{e357fccd-a995-4576-b01f-234630154e96}"),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        );
        if hr.is_ok() {
            CLSIDFromString(PCWSTR(buf.as_ptr())).ok()
        } else {
            None
        }
    };
    CACHE.lock().ok()?.get_or_insert_with(HashMap::new).insert(ext, clsid);
    clsid
}

fn is_photo(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| gallery_core::PHOTO_EXTS.iter().any(|p| p.eq_ignore_ascii_case(e)))
}

/// The shell's bitmap as returned (no shrinking, no fallback). Probe/benchmark use.
#[doc(hidden)]
pub fn shell_thumbnail_raw(path: &Path, size: u32, bigger_ok: bool) -> Result<Rgba> {
    ensure_com();
    let flags = if bigger_ok { SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK } else { SIIGBF_THUMBNAILONLY };
    shell_image(path, size, flags)
}

fn shell_image(path: &Path, size: u32, flags: SIIGBF) -> Result<Rgba> {
    let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&hstring(path), None) }
        .with_context(|| format!("SHCreateItemFromParsingName({})", path.display()))?;
    let side = size as i32;
    let hbm = unsafe { factory.GetImage(SIZE { cx: side, cy: side }, flags) }
        .with_context(|| format!("GetImage({})", path.display()))?;
    let result = hbitmap_to_rgba(hbm);
    unsafe {
        let _ = DeleteObject(hbm.into());
    }
    result
}

/// Read a (32-bpp DIB section) HBITMAP as straight RGBA. Does not free `hbm`.
pub(crate) fn hbitmap_to_rgba(hbm: HBITMAP) -> Result<Rgba> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(hbm.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _))
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        bail!("GetObjectW failed on thumbnail bitmap");
    }
    let width = bm.bmWidth as u32;
    let height = bm.bmHeight.unsigned_abs();

    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let lines = unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            bail!("CreateCompatibleDC failed");
        }
        let n = GetDIBits(
            dc,
            hbm,
            0,
            height,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        n
    };
    if lines != height as i32 {
        return Err(anyhow!("GetDIBits returned {lines} of {height} lines"));
    }
    bgra_to_rgba(&mut pixels);
    Ok(Rgba { width, height, pixels })
}

/// In-place conversion of shell-thumbnail BGRA to straight RGBA.
///
/// * Alpha all zero: the bitmap has no real alpha channel (typical for opaque
///   JPEG / video thumbnails), so the image is made fully opaque.
/// * Otherwise, if every colour channel is <= its alpha the data is treated as
///   premultiplied (what the shell produces for transparent PNGs, icons...) and
///   un-premultiplied; if any channel exceeds alpha it cannot be premultiplied,
///   so it is left as straight alpha.
pub fn bgra_to_rgba(px: &mut [u8]) {
    let mut any_alpha = false;
    let mut premultiplied = true;
    for p in px.as_chunks::<4>().0 {
        let a = p[3];
        if a != 0 {
            any_alpha = true;
        }
        if p[0] > a || p[1] > a || p[2] > a {
            premultiplied = false;
        }
    }
    if !any_alpha {
        for p in px.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        return;
    }
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
        let a = p[3] as u32;
        if premultiplied && a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// Shrink (never enlarge) so the longest edge is at most `size`, using an
/// area-average filter. Returns the input unchanged if it already fits.
pub fn fit_within(img: Rgba, size: u32) -> Rgba {
    let (w, h) = (img.width, img.height);
    if w.max(h) <= size || w == 0 || h == 0 {
        return img;
    }
    let (dw, dh) = if w >= h {
        (size, ((h as u64 * size as u64 + w as u64 / 2) / w as u64).max(1) as u32)
    } else {
        (((w as u64 * size as u64 + h as u64 / 2) / h as u64).max(1) as u32, size)
    };
    resize_area(&img, dw, dh)
}

/// Area-average downscale of straight RGBA (alpha-weighted so transparent
/// pixels do not bleed their colour into the result).
pub fn resize_area(src: &Rgba, dw: u32, dh: u32) -> Rgba {
    let (sw, sh) = (src.width as usize, src.height as usize);
    let (dw_u, dh_u) = (dw as usize, dh as usize);
    let mut out = vec![0u8; dw_u * dh_u * 4];
    // Precompute source column spans per destination column.
    let xs: Vec<(usize, usize)> = (0..dw_u)
        .map(|x| {
            let x0 = x * sw / dw_u;
            let x1 = (((x + 1) * sw).div_ceil(dw_u)).clamp(x0 + 1, sw);
            (x0, x1)
        })
        .collect();
    for y in 0..dh_u {
        let y0 = y * sh / dh_u;
        let y1 = (((y + 1) * sh).div_ceil(dh_u)).clamp(y0 + 1, sh);
        for (x, &(x0, x1)) in xs.iter().enumerate() {
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row = &src.pixels[(sy * sw + x0) * 4..(sy * sw + x1) * 4];
                for p in row.as_chunks::<4>().0 {
                    let pa = p[3] as u64;
                    r += p[0] as u64 * pa;
                    g += p[1] as u64 * pa;
                    b += p[2] as u64 * pa;
                    a += pa;
                    n += 1;
                }
            }
            let o = &mut out[(y * dw_u + x) * 4..(y * dw_u + x) * 4 + 4];
            // a == 0 (fully transparent) leaves the zero-initialised colour as is.
            if let Some(q) = (r + a / 2).checked_div(a) {
                o[0] = q as u8;
                o[1] = ((g + a / 2) / a) as u8;
                o[2] = ((b + a / 2) / a) as u8;
            }
            o[3] = ((a + n / 2) / n) as u8;
        }
    }
    Rgba { width: dw, height: dh, pixels: out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_alpha_becomes_opaque() {
        // BGRA: blue-ish pixel and red-ish pixel, alpha 0 everywhere.
        let mut px = vec![10, 20, 30, 0, 200, 100, 50, 0];
        bgra_to_rgba(&mut px);
        assert_eq!(px, vec![30, 20, 10, 255, 50, 100, 200, 255]);
    }

    #[test]
    fn premultiplied_is_unpremultiplied() {
        // Straight RGBA (200, 100, 0, 128) premultiplied -> (100, 50, 0), as BGRA.
        let mut px = vec![0, 50, 100, 128, 255, 255, 255, 255, 0, 0, 0, 0];
        bgra_to_rgba(&mut px);
        assert_eq!(&px[0..4], &[199, 100, 0, 128]);
        assert_eq!(&px[4..8], &[255, 255, 255, 255]);
        assert_eq!(&px[8..12], &[0, 0, 0, 0]);
    }

    #[test]
    fn straight_alpha_left_alone() {
        // Channel > alpha: cannot be premultiplied, keep values.
        let mut px = vec![0, 50, 200, 128];
        bgra_to_rgba(&mut px);
        assert_eq!(px, vec![200, 50, 0, 128]);
    }

    #[test]
    fn fit_within_keeps_aspect_and_averages() {
        let img = Rgba { width: 4, height: 2, pixels: [[255u8, 0, 0, 255], [0, 0, 255, 255]].repeat(4).concat() };
        let out = fit_within(img, 2);
        assert_eq!((out.width, out.height), (2, 1));
        // Each output pixel averages two red and two blue pixels.
        assert_eq!(&out.pixels[0..4], &[128, 0, 128, 255]);

        let small = Rgba { width: 3, height: 5, pixels: vec![7; 60] };
        let same = fit_within(small, 10);
        assert_eq!((same.width, same.height), (3, 5));
    }

    #[test]
    fn transparent_pixels_do_not_bleed() {
        let img = Rgba { width: 2, height: 1, pixels: vec![255, 0, 0, 255, 0, 255, 0, 0] };
        let out = resize_area(&img, 1, 1);
        assert_eq!(out.pixels, vec![255, 0, 0, 128]);
    }
}
