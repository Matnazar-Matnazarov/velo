//! The "open" dialog of Windows.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
};
use windows::core::{HSTRING, PCWSTR, w};

use crate::lang::t;

/// Shows the dialog on a background thread; `done` gets the picked files
/// (empty if cancelled).
pub fn pick_videos(done: impl FnOnce(Vec<PathBuf>) + Send + 'static) {
    std::thread::Builder::new()
        .name("velo-open".into())
        .spawn(move || {
            done(open_files().unwrap_or_else(|e| {
                if e.code() != ERROR_CANCELLED.to_hresult() {
                    log::warn!("file dialog: {e}");
                }
                Vec::new()
            }))
        })
        .expect("spawn thread");
}

fn open_files() -> windows::core::Result<Vec<PathBuf>> {
    // SAFETY: COM is started on this thread for as long as the dialog lives,
    // and the strings outlive the calls that read them.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let files = show();
        CoUninitialize();
        files
    }
}

unsafe fn show() -> windows::core::Result<Vec<PathBuf>> {
    let (videos, subtitles, title) =
        (HSTRING::from(t().videos), HSTRING::from(t().subtitles), HSTRING::from(t().open_video));
    let filters = [
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(videos.as_ptr()),
            pszSpec: w!("*.mp4;*.m4v;*.mkv;*.webm;*.mov;*.mk3d;*.mp4v;*.ts;*.m2ts;*.mts;*.m2t;*.mpg;*.mpeg;*.vob"),
        },
        COMDLG_FILTERSPEC { pszName: PCWSTR(subtitles.as_ptr()), pszSpec: w!("*.srt;*.vtt;*.ass;*.ssa;*.idx;*.sub;*.sup") },
    ];
    // SAFETY: see `open_files`.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
        dialog.SetFileTypes(&filters)?;
        dialog.SetTitle(&title)?;
        dialog.Show(None)?;
        let picked = dialog.GetResults()?;
        let mut files = Vec::new();
        for i in 0..picked.GetCount()? {
            let name = picked.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            files.push(OsString::from_wide(name.as_wide()).into());
            CoTaskMemFree(Some(name.0.cast()));
        }
        Ok(files)
    }
}
