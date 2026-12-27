use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, FileSaveDialog,
    IFileOpenDialog, IFileSaveDialog, IShellItem, SIGDN_FILESYSPATH, StrCmpLogicalW,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::export::Format;

const MEDIA_FILES: PCWSTR = w!(
    "*.mp4;*.mov;*.mkv;*.webm;*.avi;*.m4v;*.wmv;*.flv;*.mpg;*.mpeg;*.ts;*.mts;*.m2ts;*.3gp;*.ogv;*.gif;*.jpg;*.jpeg;*.jfif;*.png;*.webp;*.bmp;*.tif;*.tiff;*.heic;*.heif;*.hif;*.avif;*.jxl"
);

/// Returns nothing if the user cancels.
pub fn pick_files(owner: HWND) -> Vec<PathBuf> {
    let pick = || -> windows::core::Result<Vec<PathBuf>> {
        unsafe {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetFileTypes(&[
                COMDLG_FILTERSPEC { pszName: w!("Videos and pictures"), pszSpec: MEDIA_FILES },
                COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
            ])?;
            dialog.SetOptions(
                dialog.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM,
            )?;
            dialog.Show(owner)?;
            let items = dialog.GetResults()?;
            (0..items.GetCount()?).map(|i| path_of(&items.GetItemAt(i)?)).collect()
        }
    };
    let mut paths = pick().unwrap_or_default();
    sort_by_name(&mut paths);
    paths
}

pub fn pick_target(owner: HWND, name: &str, format: Format) -> Option<PathBuf> {
    let pick = || unsafe {
        let extension = format.extension();
        let label = HSTRING::from(format.name());
        let pattern = HSTRING::from(format!("*.{extension}"));
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: PCWSTR(label.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        }])?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM)?;
        dialog.SetDefaultExtension(&HSTRING::from(extension))?;
        dialog.SetFileName(&HSTRING::from(format!("{name}.{extension}")))?;
        dialog.Show(owner)?;
        path_of(&dialog.GetResult()?)
    };
    pick().ok()
}

/// Like Explorer, so `clip 2` comes before `clip 10`.
pub fn sort_by_name(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let (a, b) = (HSTRING::from(a.as_os_str()), HSTRING::from(b.as_os_str()));
        unsafe { StrCmpLogicalW(&a, &b) }.cmp(&0)
    });
}

unsafe fn path_of(item: &IShellItem) -> windows::core::Result<PathBuf> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        Ok(PathBuf::from(path?))
    }
}
