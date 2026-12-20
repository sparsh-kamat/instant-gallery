// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Instant Gallery: a fast, local photo and video gallery for Windows.
//!
//! Run with `--mock` (or `IG_MOCK=1`) to use generated data instead of the
//! real library. Other switches: `--dark` / `--light`, `IG_MOCK_COUNT=50000`,
//! `IG_MICA=0` (solid background), `IG_DB=path\to\library.db`.
//! Dev aids: `IG_START_PAGE=settings|photos|videos`, `IG_OPEN_VIDEO=1`
//! (open the first video in the viewer), `IG_MOCK_VIDEO_ERROR=1`,
//! `IG_TODAY=YYYY-MM-DD` (pretend it is that day, to try "On this day"),
//! `IG_SLIDE_WINDOWED=1` (slideshow without full screen, for screenshots).
//!
//! `instant-gallery.exe <photo or video>` opens that file in the viewer window
//! (the gallery window stays hidden), with the other files of its folder one
//! arrow key away (File Explorer "Open with").
//!
//! `--register-open-with` / `--unregister-open-with` add or remove the "Open
//! with" and Settings > Default apps entries for the current user and exit
//! (0 on success, 1 on failure) without opening a window or the library. The
//! installer runs them.

slint::include_modules!();

mod app;
mod backend;
mod default_app;
mod grid;
mod mock;
mod mock_player;
mod opened;
mod scrub;
mod slideshow;
mod util;
mod video;
mod viewer;
mod viewer_window;

use std::path::PathBuf;
use std::sync::Arc;

use backend::{Backend, EventSink, ThumbSink};
use slint::ComponentHandle;

fn env_flag(name: &str) -> Option<bool> {
    std::env::var(name).ok().map(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
}

fn db_path() -> PathBuf {
    if let Ok(p) = std::env::var("IG_DB") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Instant Gallery").join("library.db")
}

/// Windows 11 ships "Segoe Fluent Icons" and "Segoe UI Variable"; Windows 10
/// has the MDL2 icon font (same code points) and plain Segoe UI.
fn fonts() -> (&'static str, &'static str, &'static str) {
    let windir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let fonts = windir.join("Fonts");
    let icons = if fonts.join("SegoeIcons.ttf").exists() { "Segoe Fluent Icons" } else { "Segoe MDL2 Assets" };
    if fonts.join("SegUIVar.ttf").exists() {
        (icons, "Segoe UI Variable Text", "Segoe UI Variable Display")
    } else {
        (icons, "Segoe UI", "Segoe UI")
    }
}

/// The Win32 HWND of a window (once it has been shown), or 0.
pub(crate) fn hwnd_of<C: ComponentHandle>(ui: &C) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = ui.window().window_handle();
    match handle.window_handle() {
        Ok(h) => match h.as_raw() {
            RawWindowHandle::Win32(w) => w.hwnd.get(),
            _ => 0,
        },
        Err(_) => 0,
    }
}

/// Call `f` once the native window exists (polled every frame, up to
/// `tries` times; then `f` runs anyway with an HWND of 0).
pub(crate) fn when_window_ready<C: ComponentHandle + 'static>(weak: slint::Weak<C>, tries: u32, f: impl FnOnce(C, isize) + 'static) {
    slint::Timer::single_shot(std::time::Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else { return };
        let hwnd = hwnd_of(&ui);
        if hwnd != 0 || tries == 0 {
            if hwnd == 0 {
                log::warn!("no native window handle; folder picker and Mica are unavailable");
            }
            f(ui, hwnd);
        } else {
            when_window_ready(weak, tries - 1, f);
        }
    });
}

/// Mica and the title bar colour for the gallery window, once it has a handle.
/// Mock mode leaves the window alone unless asked, so it runs before
/// gallery-win is implemented.
pub(crate) fn style_main_window(ui: &AppWindow, hwnd: isize, dark: bool, mock: bool) {
    if hwnd != 0 && (!mock || env_flag("IG_MOCK_NATIVE").unwrap_or(false)) {
        match gallery_win::apply_window_style(hwnd, dark) {
            Ok(()) => ui.global::<Theme>().set_mica(env_flag("IG_MICA").unwrap_or(true)),
            Err(e) => log::warn!("window style: {e:#}"),
        }
    }
}

/// The windowless registration switches the installer uses.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum RegistrationCmd {
    Register,
    Unregister,
}

fn registration_cmd(args: &[String]) -> Option<RegistrationCmd> {
    args.iter().find_map(|a| match a.as_str() {
        "--register-open-with" => Some(RegistrationCmd::Register),
        "--unregister-open-with" => Some(RegistrationCmd::Unregister),
        _ => None,
    })
}

/// Runs before any UI or library setup; returns the process exit code.
fn run_registration(cmd: RegistrationCmd) -> i32 {
    let result = match cmd {
        RegistrationCmd::Register => std::env::current_exe()
            .map_err(anyhow::Error::from)
            .and_then(|exe| gallery_win::register_open_with(&exe)),
        RegistrationCmd::Unregister => {
            gallery_win::unregister_open_with();
            Ok(())
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            log::error!("{cmd:?} failed: {e:#}");
            1
        }
    }
}

fn main() -> anyhow::Result<()> {
    util::mark_start();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = registration_cmd(&args) {
        std::process::exit(run_registration(cmd));
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let mock = has("--mock") || env_flag("IG_MOCK").unwrap_or(false);
    let target = gallery_core::opened::launch_target(&args, |p| p.is_file());
    if let Some(bad) = &target.rejected {
        log::warn!("not opening {}: not an existing photo or video file", bad.display());
    }

    let ui = AppWindow::new()?;
    let vw = ViewerWindow::new()?;
    // A file opened from Explorer shows only the viewer; the gallery window
    // stays hidden until the user goes back to it.
    let viewer_only = target.file.is_some();

    let dark = if has("--dark") {
        true
    } else if has("--light") {
        false
    } else if mock {
        true
    } else {
        gallery_win::system_prefers_dark()
    };
    let (icon_font, ui_font, display_font) = fonts();
    // Each window has its own copy of the Theme global.
    let theme = ui.global::<Theme>();
    theme.set_icon_font(icon_font.into());
    theme.set_ui_font(ui_font.into());
    theme.set_display_font(display_font.into());
    let theme = vw.global::<Theme>();
    theme.set_icon_font(icon_font.into());
    theme.set_ui_font(ui_font.into());
    theme.set_display_font(display_font.into());
    ui.invoke_apply_theme(dark);
    vw.invoke_apply_theme(dark);
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    ui.set_mock(mock);

    app::wire(&ui, &vw);
    if !viewer_only {
        ui.show()?;
    }

    // The native window exists once the event loop runs. Then: fetch the HWND
    // (folder picker owner), apply Mica + the title bar colour, pick the
    // thumbnail size for this screen and start the library.
    let weak_vw = vw.as_weak();
    let setup = move |ui: AppWindow, hwnd: isize| {
        let Some(vw) = weak_vw.upgrade() else { return };
        style_main_window(&ui, hwnd, dark, mock);

        // Square-cropped tiles need more than Explorer's 256 px on big tiles and
        // high-DPI screens; the app adjusts this live as the tile size changes.
        let thumb_size = util::thumb_px(ui.get_tile_size(), ui.window().scale_factor());
        let events: EventSink = Arc::new(|ev| app::post(move |app| app.on_library_event(ev)));
        let on_thumb: ThumbSink = Arc::new(|key, result| {
            let buffer = result.and_then(|rgba| util::to_pixel_buffer(&rgba)).map_err(|e| format!("{e:#}"));
            app::post(move |app| app.on_thumbnail(key as i64, buffer));
        });
        // Opening one file must not start a full library scan (five photos
        // from Explorer would be five scans): it waits for a library view.
        let scan_on_start = target.file.is_none();
        let (backend, startup) = if mock {
            let count = std::env::var("IG_MOCK_COUNT").ok().and_then(|v| v.parse().ok()).unwrap_or(5000);
            log::info!("mock mode: {count} generated items");
            Backend::mock(count, scan_on_start, thumb_size, events, on_thumb)
        } else {
            Backend::real(db_path(), scan_on_start, thumb_size, events, on_thumb)
        };
        let app = app::App::new(&ui, &vw, backend, dark, hwnd);
        app::install(app.clone());
        app.apply_startup(startup);
        match (target.file, target.rejected) {
            (Some(file), _) => app.open_file(file),
            (None, Some(bad)) => app.show_error(format!("Instant Gallery can't open {}", util::file_name(&bad))),
            (None, None) => {}
        }
    };
    if viewer_only {
        // No gallery window to wait for.
        let weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || {
            if let Some(ui) = weak.upgrade() {
                setup(ui, 0);
            }
        });
    } else {
        // The native window exists once the event loop runs.
        when_window_ready(ui.as_weak(), 120, setup);
    }

    slint::run_event_loop()?;
    vw.hide()?;
    ui.hide()?;
    app::uninstall();
    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn registration_flags_are_recognised() {
        assert_eq!(registration_cmd(&a(&["--register-open-with"])), Some(RegistrationCmd::Register));
        assert_eq!(registration_cmd(&a(&["--unregister-open-with"])), Some(RegistrationCmd::Unregister));
        assert_eq!(registration_cmd(&a(&["--mock"])), None);
        assert_eq!(registration_cmd(&a(&[r"C:\photos\a.jpg"])), None);
        assert_eq!(registration_cmd(&[]), None);
    }
}
