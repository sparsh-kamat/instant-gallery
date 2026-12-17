//! Full-quality decoding through the Windows Imaging Component.

use std::path::Path;

use anyhow::{Context, Result};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    IWICBitmapFrameDecode, IWICBitmapSource, IWICBitmapSourceTransform, IWICImagingFactory,
    IWICPixelFormatInfo, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
    WICBitmapPaletteTypeCustom, WICBitmapTransformRotate0, WICDecodeMetadataCacheOnDemand,
    GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppRGBA,
};

use crate::com::{ensure_com, hstring, wic_factory, PropVar};
use crate::Rgba;

/// See [`crate::decode_image`].
pub(crate) fn decode_image(path: &Path, max_w: u32, max_h: u32) -> Result<Rgba> {
    ensure_com();
    let factory = wic_factory().context("creating WIC factory")?;
    let frame = open_frame(&factory, path)?;
    let orientation = frame_orientation(&frame).unwrap_or(1);
    let source: IWICBitmapSource = frame.cast()?;
    transform_to_rgba(&factory, &source, orientation, max_w, max_h)
        .with_context(|| format!("decoding {}", path.display()))
}

/// See [`crate::exif_orientation`].
pub(crate) fn exif_orientation(path: &Path) -> Option<u16> {
    ensure_com();
    let factory = wic_factory().ok()?;
    let frame = open_frame(&factory, path).ok()?;
    frame_orientation(&frame)
}

fn open_frame(factory: &IWICImagingFactory, path: &Path) -> Result<IWICBitmapFrameDecode> {
    unsafe {
        let decoder = factory
            .CreateDecoderFromFilename(&hstring(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .with_context(|| format!("no WIC decoder for {}", path.display()))?;
        Ok(decoder.GetFrame(0)?)
    }
}

/// EXIF orientation (1..=8) of a decoded frame, if it has one.
fn frame_orientation(frame: &IWICBitmapFrameDecode) -> Option<u16> {
    let reader = unsafe { frame.GetMetadataQueryReader() }.ok()?;
    // The metadata policy name works for JPEG, TIFF, and most RAW / HEIF codecs;
    // the explicit paths are fallbacks for codecs without policy support.
    const QUERIES: [PCWSTR; 3] =
        [w!("System.Photo.Orientation"), w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")];
    for q in QUERIES {
        let mut pv = PropVar::empty();
        if unsafe { reader.GetMetadataByName(q, &mut pv.0) }.is_ok() {
            if let Some(v) = pv.as_u64() {
                if (1..=8).contains(&v) {
                    return Some(v as u16);
                }
            }
        }
    }
    None
}

/// Decode `source` at the smallest native size that is still at least
/// `want_w` x `want_h` (via `IWICBitmapSourceTransform`), if that is smaller
/// than the full size. Returns the in-memory bitmap and its size.
unsafe fn native_downscale(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    want_w: u32,
    want_h: u32,
    full_w: u32,
    full_h: u32,
) -> Option<(IWICBitmapSource, u32, u32)> {
    unsafe {
        let transform: IWICBitmapSourceTransform = source.cast().ok()?;
        let (mut w, mut h) = (want_w, want_h);
        transform.GetClosestSize(&mut w, &mut h).ok()?;        if w < want_w || h < want_h || w >= full_w || h >= full_h || w == 0 || h == 0 {
            return None;
        }
        let mut format = GUID_WICPixelFormat32bppBGRA;
        transform.GetClosestPixelFormat(&mut format).ok()?;
        let info: IWICPixelFormatInfo = factory.CreateComponentInfo(&format).ok()?.cast().ok()?;
        let bpp = info.GetBitsPerPixel().ok()?;
        let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
        let mut buf = vec![0u8; stride * h as usize];
        transform
            .CopyPixels(std::ptr::null(), w, h, &format, WICBitmapTransformRotate0, stride as u32, &mut buf)
            .ok()?;
        let bitmap = factory.CreateBitmapFromMemory(w, h, &format, stride as u32, &buf).ok()?;
        Some((bitmap.cast().ok()?, w, h))
    }
}

/// Re-arrange straight RGBA pixels so an image stored with EXIF `orientation`
/// is upright. Done in memory rather than with `IWICBitmapFlipRotator`, which
/// pulls its source row by row and makes a rotated JPEG decode take tens of
/// seconds.
pub(crate) fn apply_orientation(img: Rgba, orientation: u16) -> Rgba {
    if !(2..=8).contains(&orientation) {
        return img;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let (dw, dh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; w * h * 4];
    for (y, row) in img.pixels.chunks_exact(w * 4).enumerate() {
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            let (dx, dy) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                _ => (y, w - 1 - x), // 8
            };
            let d = (dy * dw + dx) * 4;
            out[d..d + 4].copy_from_slice(px);
        }
    }
    Rgba { width: dw as u32, height: dh as u32, pixels: out }
}

/// Largest size with the aspect of `w` x `h` fitting `max_w` x `max_h`, never
/// larger than the original. A zero limit means "unlimited" on that axis.
pub(crate) fn fit_dims(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mw = if max_w == 0 { u32::MAX } else { max_w };
    let mh = if max_h == 0 { u32::MAX } else { max_h };
    if w <= mw && h <= mh {
        return (w, h);
    }
    let scale = (mw as f64 / w as f64).min(mh as f64 / h as f64);
    let tw = ((w as f64 * scale).round() as u32).clamp(1, mw);
    let th = ((h as f64 * scale).round() as u32).clamp(1, mh);
    (tw, th)
}

/// Scale (Fant) to fit, rotate per EXIF orientation, convert to straight RGBA.
pub(crate) fn transform_to_rgba(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    orientation: u16,
    max_w: u32,
    max_h: u32,
) -> Result<Rgba> {
    unsafe {
        let (mut sw, mut sh) = (0u32, 0u32);
        source.GetSize(&mut sw, &mut sh)?;
        let swap = (5..=8).contains(&orientation);
        // Fit in display orientation, then express the size in stored orientation.
        let (ow, oh) = if swap { (sh, sw) } else { (sw, sh) };
        let (tw, th) = fit_dims(ow, oh, max_w, max_h);
        let (scale_w, scale_h) = if swap { (th, tw) } else { (tw, th) };

        let mut cur: IWICBitmapSource = source.clone();
        if (scale_w, scale_h) != (sw, sh) {
            // Let the decoder shrink natively first when it can (JPEG decodes
            // at 1/2, 1/4, 1/8 scale for a fraction of the cost), then finish
            // with a high-quality Fant resample.
            if let Some((native, nw, nh)) = native_downscale(factory, source, scale_w, scale_h, sw, sh) {
                cur = native;
                sw = nw;
                sh = nh;
            }
        }
        if (scale_w, scale_h) != (sw, sh) {
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&cur, scale_w, scale_h, WICBitmapInterpolationModeFant)?;
            cur = scaler.cast()?;
        }
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(
            &cur,
            &GUID_WICPixelFormat32bppRGBA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let (mut w, mut h) = (0u32, 0u32);
        converter.GetSize(&mut w, &mut h)?;
        let stride = w as usize * 4;
        let mut pixels = vec![0u8; stride * h as usize];
        converter.CopyPixels(std::ptr::null(), stride as u32, &mut pixels)?;
        Ok(apply_orientation(Rgba { width: w, height: h, pixels }, orientation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::wic_factory;

    /// Reference: where stored pixel (x, y) lands on screen for each EXIF orientation.
    fn reference(w: usize, h: usize, px: &[u8], o: u16) -> (usize, usize, Vec<u8>) {
        let (dw, dh) = if o >= 5 { (h, w) } else { (w, h) };
        let mut out = vec![0u8; dw * dh * 4];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = match o {
                    1 => (x, y),
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (h - 1 - y, x),
                    7 => (h - 1 - y, w - 1 - x),
                    8 => (y, w - 1 - x),
                    _ => unreachable!(),
                };
                let s = (y * w + x) * 4;
                let d = (dy * dw + dx) * 4;
                out[d..d + 4].copy_from_slice(&px[s..s + 4]);
            }
        }
        (dw, dh, out)
    }

    #[test]
    fn every_exif_orientation_matches_reference() {
        crate::com::ensure_com();
        let factory = wic_factory().unwrap();
        let (w, h) = (3usize, 2usize);
        let px: Vec<u8> = (0..(w * h) as u8).flat_map(|i| [i * 10, i, 255 - i, 255]).collect();
        let bmp = unsafe {
            factory.CreateBitmapFromMemory(w as u32, h as u32, &GUID_WICPixelFormat32bppRGBA, (w * 4) as u32, &px)
        }
        .unwrap();
        let src: IWICBitmapSource = bmp.cast().unwrap();
        for o in 1..=8u16 {
            let got = transform_to_rgba(&factory, &src, o, 100, 100).unwrap();
            let (dw, dh, want) = reference(w, h, &px, o);
            assert_eq!((got.width as usize, got.height as usize), (dw, dh), "orientation {o}");
            assert_eq!(got.pixels, want, "orientation {o}");
        }
    }

    #[test]
    fn scaling_fits_rotated_box_and_never_upscales() {
        crate::com::ensure_com();
        let factory = wic_factory().unwrap();
        let (w, h) = (400u32, 200u32);
        let px = vec![128u8; (w * h * 4) as usize];
        let bmp = unsafe { factory.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppRGBA, w * 4, &px) }.unwrap();
        let src: IWICBitmapSource = bmp.cast().unwrap();
        let a = transform_to_rgba(&factory, &src, 1, 100, 100).unwrap();
        assert_eq!((a.width, a.height), (100, 50));
        // Orientation 6: displayed as 200 x 400, fit into 100 x 100 -> 50 x 100.
        let b = transform_to_rgba(&factory, &src, 6, 100, 100).unwrap();
        assert_eq!((b.width, b.height), (50, 100));
        let c = transform_to_rgba(&factory, &src, 1, 4000, 4000).unwrap();
        assert_eq!((c.width, c.height), (400, 200));
    }

    #[test]
    fn fit_dims_cases() {
        assert_eq!(fit_dims(4000, 3000, 1920, 1080), (1440, 1080));
        assert_eq!(fit_dims(3000, 4000, 1920, 1080), (810, 1080));
        assert_eq!(fit_dims(100, 50, 1920, 1080), (100, 50));
        assert_eq!(fit_dims(5000, 10, 100, 100), (100, 1));
        assert_eq!(fit_dims(4000, 3000, 0, 0), (4000, 3000));
    }
}
