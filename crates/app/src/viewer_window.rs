//! The viewer's own top-level window: where it opens and how it is shown,
//! hidden and remembered. The picture logic lives in `viewer.rs`; this file
//! owns the window itself.
//!
//! Two windows share one `App`: the gallery (`AppWindow`) and the viewer
//! (`ViewerWindow`). Closing the viewer only ever hides the viewer.

use gallery_win::ScreenRect;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};

use crate::app::{with_app, App};
use crate::backend::keys;
use crate::{AppWindow, ViewerWindow};

/// Smallest size a restored window may have (the Slint window has its own minimum too).
const MIN_W: i32 = 480;
const MIN_H: i32 = 360;

/// Window bounds in physical pixels (outer position, inner size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

impl Geometry {
    /// `"x,y,w,h,m"` as stored in the settings.
    pub fn encode(&self) -> String {
        format!("{},{},{},{},{}", self.x, self.y, self.w, self.h, self.maximized as u8)
    }

    pub fn decode(s: &str) -> Option<Geometry> {
        let mut it = s.trim().split(',').map(|p| p.trim().parse::<i32>());
        let (x, y, w, h, m) = (it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?);
        if it.next().is_some() || w <= 0 || h <= 0 {
            return None;
        }
        Some(Geometry { x, y, w, h, maximized: m != 0 })
    }
}

/// About 80% of the work area, centred in it.
pub fn default_geometry(work: ScreenRect) -> Geometry {
    let (ww, wh) = (work.right - work.left, work.bottom - work.top);
    let w = (ww * 8 / 10).max(MIN_W.min(ww));
    let h = (wh * 8 / 10).max(MIN_H.min(wh));
    Geometry { x: work.left + (ww - w) / 2, y: work.top + (wh - h) / 2, w, h, maximized: false }
}

/// Keep a saved window on a monitor that is still there: the monitor holding
/// most of it (else the nearest centre) decides; the size is capped to that
/// work area and the window is moved fully inside it. `None` without monitors.
pub fn clamp_geometry(g: Geometry, areas: &[ScreenRect]) -> Option<Geometry> {
    let overlap = |a: &ScreenRect| {
        let w = (g.x + g.w).min(a.right) - g.x.max(a.left);
        let h = (g.y + g.h).min(a.bottom) - g.y.max(a.top);
        if w > 0 && h > 0 { w as i64 * h as i64 } else { 0 }
    };
    let (cx, cy) = (g.x + g.w / 2, g.y + g.h / 2);
    let dist = |a: &ScreenRect| {
        let dx = (cx - ((a.left + a.right) / 2)) as i64;
        let dy = (cy - ((a.top + a.bottom) / 2)) as i64;
        dx * dx + dy * dy
    };
    let area = areas.iter().max_by_key(|a| (overlap(a), std::cmp::Reverse(dist(a))))?;
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    let w = g.w.clamp(MIN_W.min(aw), aw);
    let h = g.h.clamp(MIN_H.min(ah), ah);
    let x = g.x.clamp(area.left, area.right - w);
    let y = g.y.clamp(area.top, area.bottom - h);
    Some(Geometry { x, y, w, h, maximized: g.maximized })
}

impl App {
    /// The saved bounds, or about 80% of the work area of the gallery's monitor.
    fn viewer_geometry(&self) -> Option<Geometry> {
        let areas = gallery_win::work_areas();
        let main_hwnd = self.ui.upgrade().map(|ui| crate::hwnd_of(&ui)).unwrap_or(0);
        let saved = self.viewer_saved.get().and_then(|g| clamp_geometry(g, &areas));
        match saved {
            Some(g) => Some(g),
            None => gallery_win::work_area_of_window(main_hwnd).or_else(|| areas.first().copied()).map(|w| Geometry {
                maximized: false,
                ..default_geometry(w)
            }),
        }
    }

    /// Show the viewer window: the first time it opens at its remembered (or
    /// default) place; when it is already open it is only brought to the front.
    pub(crate) fn present_viewer(&self) {
        let vw = &self.viewer_win;
        if vw.window().is_visible() {
            gallery_win::bring_to_front(crate::hwnd_of(vw));
            return;
        }
        if let Err(e) = vw.show() {
            log::warn!("could not show the viewer window: {e}");
            return;
        }
        // The native window exists now, so size and place it before the first frame.
        if let Some(g) = self.viewer_geometry() {
            let w = vw.window();
            w.set_size(PhysicalSize::new(g.w as u32, g.h as u32));
            w.set_position(PhysicalPosition::new(g.x, g.y));
            w.set_maximized(g.maximized);
        }
        let hwnd = crate::hwnd_of(vw);
        gallery_win::set_dark_title_bar(hwnd, true);
        gallery_win::bring_to_front(hwnd);
        vw.invoke_focus_keys();
    }

    /// Remember where the viewer window is (not while in full screen).
    pub(crate) fn save_viewer_geometry(&self) {
        let vw = &self.viewer_win;
        let w = vw.window();
        if !w.is_visible() || w.is_fullscreen() {
            return;
        }
        let maximized = w.is_maximized();
        let previous = self.viewer_saved.get();
        let g = if maximized {
            // Keep the restored bounds from before; only the flag changes.
            let base = previous.unwrap_or_else(|| {
                let size = w.size();
                let pos = w.position();
                Geometry { x: pos.x, y: pos.y, w: size.width as i32, h: size.height as i32, maximized: false }
            });
            Geometry { maximized: true, ..base }
        } else {
            let (size, pos) = (w.size(), w.position());
            Geometry { x: pos.x, y: pos.y, w: size.width as i32, h: size.height as i32, maximized: false }
        };
        if previous != Some(g) {
            self.viewer_saved.set(Some(g));
            self.backend.set_setting(keys::VIEWER_WINDOW, &g.encode());
        }
    }

    /// The gallery window, shown if it is not (a file opened from Explorer
    /// shows only the viewer until the user goes back).
    pub fn show_main_window(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.window().is_visible() {
            return;
        }
        if let Err(e) = ui.show() {
            log::warn!("could not show the gallery window: {e}");
            return;
        }
        let (dark, mock) = (self.dark, ui.get_mock());
        crate::when_window_ready(ui.as_weak(), 120, move |ui: AppWindow, hwnd| {
            crate::style_main_window(&ui, hwnd, dark, mock);
            with_app(|a| a.hwnd.set(hwnd));
        });
    }

    /// The viewer's back arrow and Esc: show the gallery (if it is not shown
    /// yet) and close the viewer window.
    pub fn viewer_back(&self) {
        self.show_main_window();
        self.close_viewer();
    }

    /// The gallery window is closing: close the viewer with it.
    pub fn main_closing(&self) {
        if self.viewer_win.window().is_visible() || self.viewer_is_open() {
            self.close_viewer();
        }
    }
}

/// Close handlers of both windows, and the viewer window's own callbacks.
pub fn wire_windows(ui: &AppWindow, vw: &ViewerWindow) {
    use slint::CloseRequestResponse;
    // The caption x of the viewer closes the viewer only.
    vw.window().on_close_requested(|| {
        with_app(|a| a.close_viewer());
        CloseRequestResponse::HideWindow
    });
    // The gallery's caption x closes everything.
    ui.window().on_close_requested(|| {
        with_app(|a| a.main_closing());
        CloseRequestResponse::HideWindow
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(l: i32, t: i32, r: i32, b: i32) -> ScreenRect {
        ScreenRect { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn geometry_round_trips() {
        let g = Geometry { x: -1920, y: 40, w: 1600, h: 900, maximized: true };
        assert_eq!(Geometry::decode(&g.encode()), Some(g));
        assert_eq!(Geometry::decode("1,2,3"), None);
        assert_eq!(Geometry::decode("1,2,0,4,0"), None);
        assert_eq!(Geometry::decode("1,2,3,4,0,9"), None);
        assert_eq!(Geometry::decode("a,2,3,4,0"), None);
    }

    #[test]
    fn default_is_80_percent_and_centred() {
        let g = default_geometry(rect(0, 0, 1920, 1040));
        assert_eq!((g.w, g.h), (1536, 832));
        assert_eq!((g.x, g.y), (192, 104));
        let g = default_geometry(rect(1920, 0, 3840, 1080));
        assert_eq!(g.x, 1920 + (1920 - g.w) / 2);
    }

    #[test]
    fn clamp_keeps_a_window_on_a_monitor() {
        let one = [rect(0, 0, 1920, 1040)];
        // Fully inside: unchanged.
        let g = Geometry { x: 100, y: 100, w: 800, h: 600, maximized: false };
        assert_eq!(clamp_geometry(g, &one), Some(g));
        // Saved on a monitor that is gone: moves onto the remaining one.
        let far = Geometry { x: 2500, y: 100, w: 800, h: 600, maximized: false };
        let c = clamp_geometry(far, &one).unwrap();
        assert_eq!((c.x, c.w), (1920 - 800, 800));
        // Bigger than the monitor: capped.
        let big = Geometry { x: -50, y: -50, w: 5000, h: 4000, maximized: true };
        let c = clamp_geometry(big, &one).unwrap();
        assert_eq!((c.x, c.y, c.w, c.h, c.maximized), (0, 0, 1920, 1040, true));
        assert_eq!(clamp_geometry(g, &[]), None);
    }

    #[test]
    fn clamp_prefers_the_monitor_holding_the_window() {
        let two = [rect(0, 0, 1920, 1040), rect(1920, 0, 3840, 1040)];
        let g = Geometry { x: 2000, y: 50, w: 800, h: 600, maximized: false };
        assert_eq!(clamp_geometry(g, &two), Some(g));
        // Straddling: the monitor with more of it wins.
        let g = Geometry { x: 1800, y: 50, w: 800, h: 600, maximized: false };
        let c = clamp_geometry(g, &two).unwrap();
        assert!(c.x >= 1920);
    }
}
