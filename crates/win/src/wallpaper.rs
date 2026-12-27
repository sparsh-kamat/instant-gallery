//! Set a photo as the desktop wallpaper or the lock screen image.
//!
//! * Wallpaper: `IDesktopWallpaper`, the shell's own API. `SetWallpaper` with
//!   a null monitor id applies it to every monitor at once, like Windows
//!   Settings does.
//! * Lock screen: the WinRT `LockScreen` class (`Windows.System.UserProfile`),
//!   the documented way to set it. Both of its steps are WinRT async, so
//!   [`set_lock_screen`] runs them on a short-lived thread in the
//!   multithreaded COM apartment, where the blocking `join` waits are safe
//!   (callbacks arrive on a thread-pool thread instead of needing this
//!   thread to pump messages, as an STA would).
//!
//! Both functions only read the file; they never modify it. A cloud-only
//! placeholder (OneDrive / iCloud) is downloaded by the system while it
//! applies the image, exactly like Windows Settings does.

use std::path::Path;

use anyhow::{bail, Context, Result};
use windows::core::HSTRING;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};

use crate::com::ensure_com;

/// The shell's wallpaper object. Initialises COM on this thread if needed: the
/// app calls this from a new worker thread, which has no COM yet.
fn desktop_wallpaper() -> Result<IDesktopWallpaper> {
    ensure_com();
    unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }.context("creating IDesktopWallpaper")
}

/// Set `path` as the desktop wallpaper on every monitor. Safe to call from
/// any thread.
pub(crate) fn set_desktop_wallpaper(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("{} is not a file", path.display());
    }
    let wallpaper = desktop_wallpaper()?;
    // monitorid None = every monitor; the path is absolute and local.
    unsafe { wallpaper.SetWallpaper(None, &HSTRING::from(path)) }
        .with_context(|| format!("setting the wallpaper to {}", path.display()))?;
    Ok(())
}

/// Set `path` as the lock screen image. Blocking; does its WinRT work on its
/// own multithreaded-COM thread, so it is safe to call from any thread.
pub(crate) fn set_lock_screen(path: &Path) -> Result<()> {
    let path = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("ig-lockscreen".into())
        .spawn(move || on_mta_thread(&path, set_lock_screen_blocking))
        .context("spawning the lock screen thread");
    match spawned {
        Ok(handle) => handle.join().unwrap_or_else(|e| {
            log::warn!("lock screen thread panicked: {e:?}");
            anyhow::bail!("the lock screen thread panicked")
        }),
        Err(e) => Err(e),
    }
}

/// Run `f` on this thread after initialising COM as MTA, and undo it after.
fn on_mta_thread(path: &Path, f: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        // Already initialised as MTA by someone else is fine; anything else is not.
        bail!("CoInitializeEx(MTA) failed: {hr:?}");
    }
    let result = f(path);
    unsafe { CoUninitialize() };
    result
}

/// The blocking WinRT chain: StorageFile from the path, then LockScreen::SetImageFileAsync.
/// Only call on a multithreaded-COM thread (see [`set_lock_screen`]).
fn set_lock_screen_blocking(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("{} is not a file", path.display());
    }
    let file = windows::Storage::StorageFile::GetFileFromPathAsync(&HSTRING::from(path))
        .with_context(|| format!("opening {}", path.display()))?
        .join()
        .context("getting the lock screen file")?;
    windows::System::UserProfile::LockScreen::SetImageFileAsync(&file)
        .context("starting the lock screen update")?
        .join()
        .context("setting the lock screen image")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only creates the object; the wallpaper is not changed.
    #[test]
    fn wallpaper_object_works_on_a_new_thread() {
        let created = std::thread::spawn(|| desktop_wallpaper().map(|_| ()).map_err(|e| format!("{e:#}")));
        assert_eq!(created.join().expect("no panic"), Ok(()));
    }

    #[test]
    fn missing_file_is_an_error() {
        let missing = Path::new(r"C:\instant-gallery-no-such-file.jpg");
        assert!(set_desktop_wallpaper(missing).is_err());
        assert!(set_lock_screen(missing).is_err());
    }
}
