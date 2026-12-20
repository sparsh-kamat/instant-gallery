//! Small top-level window helpers: monitor work areas and raising a window.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};

/// A rectangle in virtual-screen pixels (`right` and `bottom` are exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl From<RECT> for ScreenRect {
    fn from(r: RECT) -> Self {
        ScreenRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
    }
}

fn work_area(monitor: HMONITOR) -> Option<ScreenRect> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then(|| info.rcWork.into())
}

/// Work area (the monitor minus the taskbar) of the monitor `hwnd` is on; the
/// primary monitor when `hwnd` is 0.
pub(crate) fn work_area_of_window(hwnd: isize) -> Option<ScreenRect> {
    let monitor = unsafe {
        if hwnd == 0 {
            MonitorFromWindow(HWND(std::ptr::null_mut()), MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST)
        }
    };
    work_area(monitor)
}

unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    let out = unsafe { &mut *(data.0 as *mut Vec<ScreenRect>) };
    if let Some(r) = work_area(monitor) {
        out.push(r);
    }
    BOOL(1)
}

/// Work areas of all connected monitors.
pub(crate) fn work_areas() -> Vec<ScreenRect> {
    let mut out: Vec<ScreenRect> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut out as *mut Vec<ScreenRect> as isize));
    }
    out
}

/// Restore (if minimised) and raise a window, giving it the keyboard focus.
pub(crate) fn bring_to_front(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Dark title bar only (no Mica): for windows that paint their own dark client area.
pub(crate) fn set_dark_title_bar(hwnd: isize, dark: bool) {
    if hwnd == 0 {
        return;
    }
    let dark = BOOL::from(dark);
    unsafe {
        if let Err(e) = DwmSetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        ) {
            log::debug!("DWMWA_USE_IMMERSIVE_DARK_MODE not applied: {e}");
        }
    }
}
