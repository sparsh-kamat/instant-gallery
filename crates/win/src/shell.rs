//! Known folders and Explorer / shell actions.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use windows::core::{w, HRESULT};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileOperation, IFileOpenDialog, IFileOperation, ILFree, IShellItem,
    SHCreateItemFromParsingName, SHGetKnownFolderPath, SHOpenFolderAndSelectItems,
    SHParseDisplayName, ShellExecuteW, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FOLDERID_Pictures, FOLDERID_Videos,
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::com::{ensure_com, hstring, take_pwstr_path};

pub(crate) fn default_media_folders() -> Vec<PathBuf> {
    ensure_com();
    let mut out: Vec<PathBuf> = Vec::new();
    for id in [FOLDERID_Pictures, FOLDERID_Videos] {
        let Ok(p) = (unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None) }) else {
            continue;
        };
        let path = unsafe { take_pwstr_path(p) };
        if path.as_os_str().is_empty() || !path.is_dir() {
            continue;
        }
        out.push(path);
    }
    dedupe_roots(out)
}

/// Remove duplicates (case-insensitively) and folders nested inside another
/// root, so a scan never visits the same file twice. Order is preserved.
pub(crate) fn dedupe_roots(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let key = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let keys: Vec<String> = paths.iter().map(|p| key(p)).collect();
    let mut out = Vec::new();
    for (i, p) in paths.iter().enumerate() {
        let k = &keys[i];
        let dup_or_nested = keys.iter().enumerate().any(|(j, other)| {
            if i == j {
                return false;
            }
            let same = other == k;
            let inside = k.len() > other.len()
                && k.starts_with(other.as_str())
                && k.as_bytes()[other.len()] == b'\\';
            (same && j < i) || inside
        });
        if !dup_or_nested {
            out.push(p.clone());
        }
    }
    out
}

pub(crate) fn open_with_default(path: &Path) -> Result<()> {
    ensure_com();
    let file = hstring(path);
    let h = unsafe { ShellExecuteW(None, w!("open"), &file, None, None, SW_SHOWNORMAL) };
    let code = h.0 as isize;
    if code <= 32 {
        bail!("ShellExecute(open) failed for {} (code {code})", path.display());
    }
    Ok(())
}

pub(crate) fn reveal_in_explorer(path: &Path) -> Result<()> {
    ensure_com();
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&hstring(path), None, &mut pidl, 0, None)
            .with_context(|| format!("SHParseDisplayName({})", path.display()))?;
        // cidl = 0 with a full item PIDL: open the parent folder, select the item.
        let r = SHOpenFolderAndSelectItems(pidl, None, 0);
        ILFree(Some(pidl));
        r.context("SHOpenFolderAndSelectItems")?;
    }
    Ok(())
}

pub(crate) fn move_to_recycle_bin(path: &Path) -> Result<()> {
    ensure_com();
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        // FOF_WANTNUKEWARNING: if an item cannot be recycled (e.g. network share,
        // drive without a Recycle Bin) the shell asks before deleting it for good
        // instead of silently destroying it.
        op.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOF_NOCONFIRMATION
                | FOF_SILENT
                | FOF_NOERRORUI
                | FOF_WANTNUKEWARNING
                | FOFX_RECYCLEONDELETE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&hstring(path), None)
            .with_context(|| format!("cannot open {}", path.display()))?;
        op.DeleteItem(&item, None)?;
        op.PerformOperations().with_context(|| format!("recycling {}", path.display()))?;
        if op.GetAnyOperationsAborted()?.as_bool() {
            bail!("recycling {} was aborted", path.display());
        }
    }
    Ok(())
}

pub(crate) fn pick_folder(owner: isize) -> Option<PathBuf> {
    ensure_com();
    let result = unsafe {
        (|| -> windows::core::Result<PathBuf> {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let opts = dialog.GetOptions()?;
            dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            let hwnd = (owner != 0).then_some(HWND(owner as *mut _));
            dialog.Show(hwnd)?;
            let item = dialog.GetResult()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            Ok(take_pwstr_path(p))
        })()
    };
    match result {
        Ok(p) if !p.as_os_str().is_empty() => Some(p),
        Ok(_) => None,
        Err(e) => {
            if e.code() != HRESULT::from_components(1, 7, ERROR_CANCELLED.0) {
                log::warn!("folder picker failed: {e}");
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_removes_duplicates_and_nested() {
        let v = vec![
            PathBuf::from(r"C:\Users\a\Pictures"),
            PathBuf::from(r"C:\Users\a\pictures\"),
            PathBuf::from(r"C:\Users\a\Pictures\Camera"),
            PathBuf::from(r"C:\Users\a\Videos"),
            PathBuf::from(r"C:\Users\a\PicturesOld"),
        ];
        let out = dedupe_roots(v);
        assert_eq!(
            out,
            vec![
                PathBuf::from(r"C:\Users\a\Pictures"),
                PathBuf::from(r"C:\Users\a\Videos"),
                PathBuf::from(r"C:\Users\a\PicturesOld"),
            ]
        );
    }

    #[test]
    fn known_folders_exist() {
        for p in default_media_folders() {
            assert!(p.is_dir(), "{}", p.display());
        }
    }

    /// Creates a file in a fresh temp directory and recycles it. Ignored by
    /// default because each run leaves a tiny file in the Recycle Bin.
    #[test]
    #[ignore]
    fn recycle_own_temp_file() {
        let dir = std::env::temp_dir().join(format!("gallery-win-recycle-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ig-recycle-me.txt");
        std::fs::write(&file, b"gallery-win test file, safe to delete").unwrap();
        move_to_recycle_bin(&file).unwrap();
        assert!(!file.exists());
        assert!(move_to_recycle_bin(&file).is_err(), "missing file must be an error");
        std::fs::remove_dir(&dir).unwrap();
    }
}
