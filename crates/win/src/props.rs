//! Metadata from the Windows property system.

use std::path::Path;

use anyhow::Result;
use gallery_core::{MediaKind, Metadata};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_Image_HorizontalSize, PKEY_Image_VerticalSize, PKEY_Media_DateEncoded, PKEY_Media_Duration,
    PKEY_Photo_DateTaken, PKEY_Video_FrameHeight, PKEY_Video_FrameWidth,
    PKEY_Video_Orientation,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, SHGetPropertyStoreFromParsingName, GETPROPERTYSTOREFLAGS, GPS_BESTEFFORT,
    GPS_DEFAULT, GPS_FASTPROPERTIESONLY,
};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};

use crate::com::{ensure_com, filetime_to_unix, hstring, PropVar};

/// How the property store is obtained. Only exposed so the probe example can
/// compare strategies; [`crate::ShellMetadata`] uses [`StoreMode::DEFAULT`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreMode {
    /// `SHGetPropertyStoreFromParsingName(GPS_DEFAULT | GPS_BESTEFFORT)`.
    Direct,
    /// `IShellItem2::GetPropertyStore(GPS_DEFAULT)`.
    ItemDefault,
    /// `IShellItem2::GetPropertyStore(GPS_FASTPROPERTIESONLY)`.
    ItemFast,
    /// `IShellItem2::GetPropertyStoreForKeys(keys, GPS_DEFAULT | GPS_BESTEFFORT)`.
    ItemForKeys,
}

impl StoreMode {
    pub const DEFAULT: StoreMode = StoreMode::Direct;
}

const PHOTO_KEYS: [PROPERTYKEY; 3] = [PKEY_Photo_DateTaken, PKEY_Image_HorizontalSize, PKEY_Image_VerticalSize];
const VIDEO_KEYS: [PROPERTYKEY; 5] = [
    PKEY_Media_DateEncoded,
    PKEY_Video_FrameWidth,
    PKEY_Video_FrameHeight,
    PKEY_Media_Duration,
    PKEY_Video_Orientation,
];

/// Read metadata with an explicit strategy. Never panics; failures give defaults.
#[doc(hidden)]
pub fn read_metadata_with(path: &Path, kind: MediaKind, mode: StoreMode) -> Metadata {
    ensure_com();
    match read_inner(path, kind, mode) {
        Ok(m) => m,
        Err(e) => {
            log::debug!("metadata for {}: {e:#}", path.display());
            Metadata::default()
        }
    }
}

fn open_store(path: &Path, kind: MediaKind, mode: StoreMode) -> Result<IPropertyStore> {
    let name = hstring(path);
    let keys: &[PROPERTYKEY] = match kind {
        MediaKind::Photo => &PHOTO_KEYS,
        MediaKind::Video => &VIDEO_KEYS,
    };
    unsafe {
        let store = match mode {
            StoreMode::Direct => {
                SHGetPropertyStoreFromParsingName(&name, None, GPS_DEFAULT | GPS_BESTEFFORT)?
            }
            other => {
                let item: IShellItem2 = SHCreateItemFromParsingName(&name, None)?;
                match other {
                    StoreMode::ItemDefault => item.GetPropertyStore(GPS_DEFAULT)?,
                    StoreMode::ItemFast => item.GetPropertyStore(GPS_FASTPROPERTIESONLY)?,
                    _ => item.GetPropertyStoreForKeys(keys, GETPROPERTYSTOREFLAGS(GPS_DEFAULT.0 | GPS_BESTEFFORT.0))?,
                }
            }
        };
        Ok(store)
    }
}

fn get(store: &IPropertyStore, key: &PROPERTYKEY) -> PropVar {
    match unsafe { store.GetValue(key) } {
        Ok(v) => PropVar(v),
        Err(_) => PropVar::empty(),
    }
}

fn read_inner(path: &Path, kind: MediaKind, mode: StoreMode) -> Result<Metadata> {
    let store = open_store(path, kind, mode)?;
    let dim = |k: &PROPERTYKEY| get(&store, k).as_u64().and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
    let mut m = Metadata::default();
    match kind {
        MediaKind::Photo => {
            m.taken = get(&store, &PKEY_Photo_DateTaken).as_filetime().and_then(filetime_to_unix);
            // The Windows photo property handlers already report these in
            // display orientation (EXIF rotation applied): no swap needed.
            m.width = dim(&PKEY_Image_HorizontalSize);
            m.height = dim(&PKEY_Image_VerticalSize);
        }
        MediaKind::Video => {
            m.taken = get(&store, &PKEY_Media_DateEncoded).as_filetime().and_then(filetime_to_unix);
            m.width = dim(&PKEY_Video_FrameWidth);
            m.height = dim(&PKEY_Video_FrameHeight);
            // Frame size is as stored; phone videos add a rotation in degrees.
            if let Some(deg) = get(&store, &PKEY_Video_Orientation).as_u64() {
                if deg == 90 || deg == 270 {
                    std::mem::swap(&mut m.width, &mut m.height);
                }
            }
            // 100-ns units -> milliseconds.
            m.duration_ms = get(&store, &PKEY_Media_Duration).as_u64().map(|d| d / 10_000).filter(|&d| d > 0);
        }
    }
    Ok(m)
}
