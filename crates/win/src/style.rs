//! Windows 11 window styling (Mica, dark title bar) and the system theme.

use anyhow::{bail, Result};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

pub(crate) fn apply_window_style(hwnd: isize, dark: bool) -> Result<()> {
    if hwnd == 0 {
        bail!("apply_window_style: null window handle");
    }
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        // Attribute 20 exists from Windows 10 20H1; 38 (system backdrop) from
        // Windows 11 22H2. Older builds reject them: that is not an error for us.
        let dark = BOOL::from(dark);
        if let Err(e) = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        ) {
            log::debug!("DWMWA_USE_IMMERSIVE_DARK_MODE not applied: {e}");
        }
        let backdrop = DWMSBT_MAINWINDOW;
        if let Err(e) = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as *const _,
            std::mem::size_of_val(&backdrop) as u32,
        ) {
            log::debug!("DWMWA_SYSTEMBACKDROP_TYPE not applied: {e}");
        }
    }
    Ok(())
}

pub(crate) fn system_prefers_dark() -> bool {
    let mut value: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    err.is_ok() && value == 0
}
