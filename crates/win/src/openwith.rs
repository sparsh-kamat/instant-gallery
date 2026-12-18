//! File Explorer "Open with" for the portable (unpackaged) exe, and the
//! Windows Settings > Default apps page.
//!
//! Windows does not let an app make itself the default for a file type; an
//! app can only register as a candidate (everything below is per user, under
//! `HKCU\Software`) and send the user to Settings to choose it. The Store
//! version declares its file types in the MSIX manifest instead, so none of
//! the registry code runs there.
//!
//! The registry functions take a `base` sub-path under `HKEY_CURRENT_USER`
//! (empty for the real thing) so the tests can work in a throwaway tree.

use std::path::Path;

use anyhow::{bail, Context, Result};
use gallery_core::{PHOTO_EXTS, VIDEO_EXTS};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Storage::Packaging::Appx::{GetCurrentPackageFamilyName, GetCurrentPackageFullName};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_NONE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::com::{ensure_com, hstring};

const PROGID_PHOTO: &str = "InstantGallery.Photo";
const PROGID_VIDEO: &str = "InstantGallery.Video";
const APP_NAME: &str = "Instant Gallery";
const APP_EXE_KEY: &str = "instant-gallery.exe";
const DESCRIPTION: &str = "A fast, local photo and video gallery for Windows.";

/// Package-relative application id in the MSIX manifest.
const PACKAGED_APP_ID: &str = "App";

/// `APPMODEL_ERROR_NO_PACKAGE`.
const NO_PACKAGE: WIN32_ERROR = WIN32_ERROR(15700);

/// True when running from an installed package (Microsoft Store / MSIX).
pub fn is_packaged() -> bool {
    let mut len = 0u32;
    let err = unsafe { GetCurrentPackageFullName(&mut len, None) };
    err != NO_PACKAGE
}

fn package_family_name() -> Option<String> {
    let mut len = 0u32;
    let err = unsafe { GetCurrentPackageFamilyName(&mut len, None) };
    if err != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let err = unsafe { GetCurrentPackageFamilyName(&mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if err != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// The Settings URI for the Default apps page: our own entry when it can be
/// named, the plain page otherwise.
pub(crate) fn default_apps_uri(packaged: bool, family: Option<&str>) -> String {
    match (packaged, family) {
        (true, Some(f)) => format!("ms-settings:defaultapps?registeredAUMID={f}!{PACKAGED_APP_ID}"),
        (true, None) => "ms-settings:defaultapps".to_string(),
        (false, _) => "ms-settings:defaultapps?registeredAppUser=Instant%20Gallery".to_string(),
    }
}

/// Open Windows Settings > Default apps, at Instant Gallery when possible.
pub fn open_default_apps_settings() -> Result<()> {
    ensure_com();
    let uri = default_apps_uri(is_packaged(), package_family_name().as_deref());
    if launch(&uri).is_ok() {
        return Ok(());
    }
    launch("ms-settings:defaultapps")
}

fn launch(uri: &str) -> Result<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let h = unsafe { ShellExecuteW(None, w!("open"), &hstring(Path::new(uri)), None, None, SW_SHOWNORMAL) };
    let code = h.0 as isize;
    if code <= 32 {
        bail!("could not open {uri} (code {code})");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Registry plumbing

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(err: WIN32_ERROR, what: &str) -> Result<()> {
    if err == ERROR_SUCCESS {
        Ok(())
    } else {
        bail!("{what}: Windows error {}", err.0)
    }
}

fn join(base: &str, rest: &str) -> String {
    if base.is_empty() {
        rest.to_string()
    } else {
        format!("{base}\\{rest}")
    }
}

struct Key(HKEY);

impl Key {
    fn create(path: &str) -> Result<Key> {
        let mut key = HKEY::default();
        let p = wide(path);
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(p.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
        check(err, &format!("creating HKCU\\{path}"))?;
        Ok(Key(key))
    }

    fn open_for_write(path: &str) -> Option<Key> {
        let mut key = HKEY::default();
        let p = wide(path);
        let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), None, KEY_SET_VALUE, &mut key) };
        (err == ERROR_SUCCESS).then_some(Key(key))
    }

    /// Set a string value; `name` of `""` is the key's default value.
    fn set_str(&self, name: &str, value: &str) -> Result<()> {
        let n = wide(name);
        let v = wide(value);
        let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
        check(
            unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_SZ, Some(bytes)) },
            &format!("writing value '{name}'"),
        )
    }

    /// An empty value (type `REG_NONE`), the usual shape of `OpenWithProgids` entries.
    fn set_marker(&self, name: &str) -> Result<()> {
        let n = wide(name);
        check(
            unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_NONE, Some(&[])) },
            &format!("writing value '{name}'"),
        )
    }

    fn delete_value(&self, name: &str) {
        let n = wide(name);
        let err = unsafe { RegDeleteValueW(self.0, PCWSTR(n.as_ptr())) };
        if err != ERROR_SUCCESS && err != ERROR_FILE_NOT_FOUND {
            log::debug!("deleting value '{name}': error {}", err.0);
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Create `path` (under HKCU) and write its values in one go.
fn put(path: &str, values: &[(&str, &str)]) -> Result<()> {
    let key = Key::create(path)?;
    for (name, value) in values {
        key.set_str(name, value)?;
    }
    Ok(())
}

fn get_str(path: &str, name: &str) -> Option<String> {
    let p = wide(path);
    let n = wide(name);
    let mut len = 0u32;
    let probe = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, None, Some(&mut len))
    };
    if probe != ERROR_SUCCESS || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
    let mut len = (buf.len() * 2) as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn delete_tree(path: &str) {
    let p = wide(path);
    let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr())) };
    if err != ERROR_SUCCESS && err != ERROR_FILE_NOT_FOUND {
        log::debug!("deleting HKCU\\{path}: error {}", err.0);
    }
}

// ---------------------------------------------------------------------------
// Registration

fn classes(base: &str, rest: &str) -> String {
    join(base, &format!(r"Software\Classes\{rest}"))
}

fn open_command(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

fn prog_id_of(ext: &str) -> &'static str {
    if PHOTO_EXTS.contains(&ext) {
        PROGID_PHOTO
    } else {
        PROGID_VIDEO
    }
}

fn all_exts() -> impl Iterator<Item = &'static str> {
    PHOTO_EXTS.iter().chain(VIDEO_EXTS.iter()).copied()
}

pub(crate) fn register_in(base: &str, exe: &Path) -> Result<()> {
    let command = open_command(exe);
    let icon = format!("\"{}\",0", exe.display());

    for (prog_id, name) in [(PROGID_PHOTO, "Photo"), (PROGID_VIDEO, "Video")] {
        put(&classes(base, prog_id), &[("", &format!("{APP_NAME} {name}"))])?;
        put(&classes(base, &format!(r"{prog_id}\DefaultIcon")), &[("", &icon)])?;
        put(&classes(base, &format!(r"{prog_id}\shell\open\command")), &[("", &command)])?;
    }

    // The app entry Explorer's "Open with" list reads.
    let app = classes(base, &format!(r"Applications\{APP_EXE_KEY}"));
    put(&app, &[("FriendlyAppName", APP_NAME)])?;
    put(&format!(r"{app}\DefaultIcon"), &[("", &icon)])?;
    put(&format!(r"{app}\shell\open\command"), &[("", &command)])?;
    let supported = Key::create(&format!(r"{app}\SupportedTypes"))?;
    for ext in all_exts() {
        supported.set_str(&format!(".{ext}"), "")?;
    }

    // Offered for each extension, without claiming it.
    for ext in all_exts() {
        let key = Key::create(&classes(base, &format!(r".{ext}\OpenWithProgids")))?;
        key.set_marker(prog_id_of(ext))?;
    }

    // Capabilities: lists the app under Settings > Default apps.
    let caps = join(base, r"Software\Instant Gallery\Capabilities");
    put(&caps, &[("ApplicationName", APP_NAME), ("ApplicationDescription", DESCRIPTION)])?;
    let assoc = Key::create(&format!(r"{caps}\FileAssociations"))?;
    for ext in all_exts() {
        assoc.set_str(&format!(".{ext}"), prog_id_of(ext))?;
    }
    put(
        &join(base, r"Software\RegisteredApplications"),
        &[(APP_NAME, r"Software\Instant Gallery\Capabilities")],
    )?;
    Ok(())
}

pub(crate) fn unregister_in(base: &str) {
    // Only our own value in each extension's list; never the extension key.
    for ext in all_exts() {
        if let Some(key) = Key::open_for_write(&classes(base, &format!(r".{ext}\OpenWithProgids"))) {
            key.delete_value(prog_id_of(ext));
        }
    }
    for rest in [PROGID_PHOTO.to_string(), PROGID_VIDEO.to_string(), format!(r"Applications\{APP_EXE_KEY}")] {
        delete_tree(&classes(base, &rest));
    }
    delete_tree(&join(base, r"Software\Instant Gallery"));
    if let Some(key) = Key::open_for_write(&join(base, r"Software\RegisteredApplications")) {
        key.delete_value(APP_NAME);
    }
}

pub(crate) fn registered_in(base: &str, exe: &Path) -> bool {
    let command = open_command(exe);
    let same = |prog_id: &str| {
        get_str(&classes(base, &format!(r"{prog_id}\shell\open\command")), "")
            .is_some_and(|c| c.eq_ignore_ascii_case(&command))
    };
    same(PROGID_PHOTO)
        && same(PROGID_VIDEO)
        && get_str(&join(base, r"Software\RegisteredApplications"), APP_NAME).is_some()
}

fn notify() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Add Instant Gallery to the "Open with" list for photos and videos and to
/// Settings > Default apps (current user only).
pub fn register_open_with(exe: &Path) -> Result<()> {
    let result = register_in("", exe).context("registering Instant Gallery for photos and videos");
    notify();
    result
}

/// Undo [`register_open_with`]. Leaves every other app's entries alone.
pub fn unregister_open_with() {
    unregister_in("");
    notify();
}

/// True if Instant Gallery is registered and the registration points at `exe`.
pub fn open_with_registered(exe: &Path) -> bool {
    registered_in("", exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway registry tree, deleted on drop.
    struct Sandbox(String);

    impl Sandbox {
        fn new() -> Sandbox {
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            Sandbox(format!(r"Software\InstantGalleryTest-{}-{n}", std::process::id()))
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            delete_tree(&self.0);
        }
    }

    fn exists(path: &str) -> bool {
        let mut key = HKEY::default();
        let p = wide(path);
        let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), None, KEY_SET_VALUE, &mut key) };
        if err == ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(key);
            }
        }
        err == ERROR_SUCCESS
    }

    #[test]
    fn uris() {
        assert_eq!(default_apps_uri(false, None), "ms-settings:defaultapps?registeredAppUser=Instant%20Gallery");
        assert_eq!(
            default_apps_uri(true, Some("Skamat.InstantGallery_abc123")),
            "ms-settings:defaultapps?registeredAUMID=Skamat.InstantGallery_abc123!App"
        );
        assert_eq!(default_apps_uri(true, None), "ms-settings:defaultapps");
    }

    #[test]
    fn a_test_process_is_not_packaged() {
        assert!(!is_packaged());
    }

    #[test]
    fn register_and_unregister_round_trip() {
        let sb = Sandbox::new();
        let base = sb.0.as_str();
        let exe = Path::new(r"C:\Apps\Instant Gallery\instant-gallery.exe");
        assert!(!registered_in(base, exe));

        // Another app's entry for .jpg must survive both ways.
        let jpg = classes(base, r".jpg\OpenWithProgids");
        Key::create(&jpg).unwrap().set_str("OtherApp.jpg", "x").unwrap();

        register_in(base, exe).unwrap();
        assert!(registered_in(base, exe));
        assert!(!registered_in(base, Path::new(r"D:\elsewhere\instant-gallery.exe")), "points at another exe");
        assert_eq!(
            get_str(&classes(base, r"InstantGallery.Photo\shell\open\command"), "").unwrap(),
            r#""C:\Apps\Instant Gallery\instant-gallery.exe" "%1""#
        );
        assert_eq!(
            get_str(&join(base, r"Software\Instant Gallery\Capabilities\FileAssociations"), ".mp4").unwrap(),
            "InstantGallery.Video"
        );
        assert_eq!(
            get_str(&join(base, r"Software\RegisteredApplications"), "Instant Gallery").unwrap(),
            r"Software\Instant Gallery\Capabilities"
        );
        assert_eq!(get_str(&classes(base, r"Applications\instant-gallery.exe"), "FriendlyAppName").unwrap(), "Instant Gallery");

        // Registering again is fine; a moved exe makes the old registration stale.
        register_in(base, exe).unwrap();
        let moved = Path::new(r"C:\New\instant-gallery.exe");
        assert!(!registered_in(base, moved));
        register_in(base, moved).unwrap();
        assert!(registered_in(base, moved));

        unregister_in(base);
        assert!(!registered_in(base, moved));
        assert!(!exists(&classes(base, "InstantGallery.Photo")));
        assert!(!exists(&classes(base, "InstantGallery.Video")));
        assert!(!exists(&classes(base, r"Applications\instant-gallery.exe")));
        assert!(!exists(&join(base, r"Software\Instant Gallery")));
        // The extension keys stay, with the other app's value intact.
        assert!(exists(&jpg));
        assert_eq!(get_str(&jpg, "OtherApp.jpg").as_deref(), Some("x"));
        assert!(get_str(&jpg, "InstantGallery.Photo").is_none());
        unregister_in(base); // idempotent
    }
}
