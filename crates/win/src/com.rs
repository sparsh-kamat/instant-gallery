//! Per-thread COM initialisation and small FFI helpers shared by the modules.

use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::core::{HSTRING, PWSTR};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};

/// COM state of one thread. Dropped (in thread-local teardown) when the thread
/// exits: cached COM objects are released first, then `CoUninitialize` is called
/// if (and only if) our `CoInitializeEx` succeeded.
struct ComThread {
    owns_init: bool,
    wic: RefCell<Option<IWICImagingFactory>>,
}

impl ComThread {
    fn new() -> Self {
        // S_OK and S_FALSE both need a balancing CoUninitialize.
        // RPC_E_CHANGED_MODE means the thread is already MTA (someone else's
        // choice): COM is usable, but we must not uninitialise it.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let owns_init = hr.is_ok();
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            log::warn!("CoInitializeEx failed: {hr:?}");
        }
        ComThread { owns_init, wic: RefCell::new(None) }
    }
}

impl Drop for ComThread {
    fn drop(&mut self) {
        self.wic.get_mut().take();
        if self.owns_init {
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static COM: ComThread = ComThread::new();
}

/// Make sure COM is initialised on this thread (STA unless the thread was
/// already MTA). Cheap after the first call.
pub(crate) fn ensure_com() {
    let _ = COM.try_with(|_| ());
}

/// The WIC factory for this thread (created once per thread, then cached).
pub(crate) fn wic_factory() -> windows::core::Result<IWICImagingFactory> {
    let cached = COM.try_with(|c| c.wic.borrow().clone()).ok().flatten();
    if let Some(f) = cached {
        return Ok(f);
    }
    let f: IWICImagingFactory =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
    let _ = COM.try_with(|c| *c.wic.borrow_mut() = Some(f.clone()));
    Ok(f)
}

pub(crate) fn hstring(path: &Path) -> HSTRING {
    HSTRING::from(path)
}

/// Copy a COM-allocated wide string into a `PathBuf` and free it with `CoTaskMemFree`.
pub(crate) unsafe fn take_pwstr_path(p: PWSTR) -> PathBuf {
    if p.is_null() {
        return PathBuf::new();
    }
    let s = OsString::from_wide(unsafe { p.as_wide() });
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    PathBuf::from(s)
}

/// True if reading the file's content would make a cloud provider (OneDrive,
/// iCloud, ...) download it first: a dehydrated placeholder or an offline file.
/// Only reads attributes, never opens the file.
pub fn is_cloud_placeholder(path: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{
        GetFileAttributesW, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, INVALID_FILE_ATTRIBUTES,
    };
    let attrs = unsafe { GetFileAttributesW(&hstring(path)) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return false;
    }
    let mask = FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0 | FILE_ATTRIBUTE_OFFLINE.0;
    attrs & mask != 0
}

/// Owns a `PROPVARIANT` and clears it on drop.
pub(crate) struct PropVar(pub PROPVARIANT);

impl Drop for PropVar {
    fn drop(&mut self) {
        unsafe {
            let _ = PropVariantClear(&mut self.0);
        }
    }
}

impl PropVar {
    pub(crate) fn empty() -> Self {
        PropVar(PROPVARIANT::default())
    }

    fn vt(&self) -> u16 {
        unsafe { self.0.Anonymous.Anonymous.vt.0 }
    }

    /// Any unsigned / signed integer type, widened. `None` for other types.
    pub(crate) fn as_u64(&self) -> Option<u64> {
        use windows::Win32::System::Variant::*;
        let v = unsafe { &self.0.Anonymous.Anonymous.Anonymous };
        let vt = self.vt();
        unsafe {
            match vt {
                x if x == VT_UI1.0 => Some(v.bVal as u64),
                x if x == VT_UI2.0 => Some(v.uiVal as u64),
                x if x == VT_UI4.0 => Some(v.ulVal as u64),
                x if x == VT_UI8.0 => Some(v.uhVal),
                x if x == VT_I2.0 => u64::try_from(v.iVal).ok(),
                x if x == VT_I4.0 => u64::try_from(v.lVal).ok(),
                x if x == VT_I8.0 => u64::try_from(v.hVal).ok(),
                _ => None,
            }
        }
    }

    /// A `VT_FILETIME` value as raw 100-ns ticks since 1601.
    pub(crate) fn as_filetime(&self) -> Option<u64> {
        use windows::Win32::System::Variant::VT_FILETIME;
        if self.vt() != VT_FILETIME.0 {
            return None;
        }
        let ft = unsafe { self.0.Anonymous.Anonymous.Anonymous.filetime };
        Some(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64)
    }
}

/// FILETIME ticks (100 ns since 1601-01-01 UTC) to Unix seconds.
/// Zero (the "unset" FILETIME) maps to `None`.
pub fn filetime_to_unix(ticks: u64) -> Option<i64> {
    const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;
    if ticks == 0 {
        return None;
    }
    let ticks = i64::try_from(ticks).ok()?;
    Some((ticks - EPOCH_DIFF_TICKS).div_euclid(10_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetime_conversion() {
        assert_eq!(filetime_to_unix(0), None);
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), Some(0));
        // 2024-01-01T00:00:00Z = 1704067200
        assert_eq!(filetime_to_unix(133_485_408_000_000_000), Some(1_704_067_200));
        // Sub-second part is truncated towards the past.
        assert_eq!(filetime_to_unix(133_485_408_009_999_999), Some(1_704_067_200));
        // Before 1970 floors correctly.
        assert_eq!(filetime_to_unix(116_444_735_995_000_000), Some(-1));
        assert_eq!(filetime_to_unix(u64::MAX), None);
    }

    #[test]
    fn com_init_is_idempotent() {
        ensure_com();
        ensure_com();
        assert!(wic_factory().is_ok());
        assert!(wic_factory().is_ok());
    }
}
