//! Windows: shell folders, the media overlay, the common file dialog and the
//! clipboard.

mod dialog;
mod media;

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use velo_render::Shot;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::UI::Shell::{
    FOLDERID_Fonts, FOLDERID_LocalAppData, FOLDERID_Pictures, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT,
    SHGetKnownFolderPath,
};
use windows::core::GUID;
use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use winit::window::{Icon, WindowAttributes};

pub use dialog::pick_videos;
pub use media::MediaControls;

/// Before anything else in `main`. The program has no console of its own, or
/// one would flash up behind the player; started from a terminal it writes
/// there.
pub fn prepare() {
    // SAFETY: no arguments to get wrong; it fails when there is no terminal.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: the string is read before it is freed, once, as documented.
    unsafe {
        let text = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        Some(path.into())
    }
}

/// Where programs keep their settings.
pub fn config() -> Option<PathBuf> {
    known_folder(&FOLDERID_RoamingAppData)
}

/// Where programs keep what they remember between runs.
pub fn state() -> Option<PathBuf> {
    known_folder(&FOLDERID_LocalAppData)
}

/// The user's picture folder.
pub fn pictures() -> Option<PathBuf> {
    known_folder(&FOLDERID_Pictures)
}

/// The folders with fonts in them: for all users, and for this one.
pub fn fonts() -> Vec<PathBuf> {
    let own = known_folder(&FOLDERID_LocalAppData).map(|d| d.join("Microsoft\\Windows\\Fonts"));
    known_folder(&FOLDERID_Fonts).into_iter().chain(own).collect()
}

/// Paths are shown in full: Windows has no short name for the home folder.
pub fn short_path(path: String) -> String {
    path
}

/// The address of a file for other programs, which nothing here asks for.
pub fn file_url(_path: &Path) -> String {
    String::new()
}

/// Windows passes paths, never addresses.
pub fn file_path(_url: &str) -> Option<PathBuf> {
    None
}

/// The locale of the user, such as `ru-RU`.
pub fn locale() -> String {
    let mut name = [0u16; 85];
    // SAFETY: the function writes at most the length of the slice.
    let n = unsafe { GetUserDefaultLocaleName(&mut name) }.max(1) as usize;
    String::from_utf16_lossy(&name[..n - 1])
}

/// Gives the window the icon of the program and the shadow of other windows.
pub fn dress(window: WindowAttributes) -> WindowAttributes {
    // Number 1 is the icon that build.rs puts in.
    let icon = Icon::from_resource(1, None).ok();
    window.with_window_icon(icon.clone()).with_taskbar_icon(icon).with_undecorated_shadow(true)
}

pub fn tiles_windows() -> bool {
    false
}

/// Keeps the screen on while a video plays. Lives on the thread of the window:
/// Windows forgets the wish when the thread that made it ends.
pub struct Inhibitor {
    on: bool,
}

impl Inhibitor {
    pub fn new() -> Self {
        Self { on: false }
    }

    pub fn set(&mut self, on: bool) {
        if on != self.on {
            self.on = on;
            let wish = if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
            // SAFETY: takes flags only.
            unsafe { SetThreadExecutionState(wish) };
        }
    }
}

/// `shot` as a device-independent bitmap: header, then rows from the bottom
/// up, blue first, each padded to four bytes.
fn dib(shot: &Shot) -> Vec<u8> {
    let (w, h) = (shot.width as usize, shot.height as usize);
    let row = (w * 3).next_multiple_of(4);
    let mut out = Vec::with_capacity(40 + row * h);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&BI_RGB.0.to_le_bytes());
    out.extend_from_slice(&((row * h) as u32).to_le_bytes());
    out.resize(size_of::<BITMAPINFOHEADER>(), 0);
    for y in (0..h).rev() {
        for p in shot.rgb[y * w * 3..(y + 1) * w * 3].as_chunks::<3>().0 {
            out.extend_from_slice(&[p[2], p[1], p[0]]);
        }
        out.resize(out.len() + row - w * 3, 0);
    }
    out
}

/// What is on the clipboard, if it is text.
pub fn clipboard_text() -> Option<String> {
    // SAFETY: the memory is only read while the clipboard is open and the
    // memory locked, and not past its length.
    unsafe {
        OpenClipboard(None).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|data| {
            let memory = HGLOBAL(data.0);
            let from = GlobalLock(memory).cast::<u16>();
            if from.is_null() {
                return None;
            }
            let all = std::slice::from_raw_parts(from, GlobalSize(memory) / 2);
            let text = String::from_utf16_lossy(all.split(|c| *c == 0).next().unwrap_or_default());
            let _ = GlobalUnlock(memory);
            Some(text)
        });
        let _ = CloseClipboard();
        text
    }
}

/// Puts the picture on the clipboard.
pub fn copy_picture(shot: &Shot, _png: &Path) -> bool {
    let data = dib(shot);
    // SAFETY: the memory is as long as what is copied into it, and belongs to
    // the clipboard once that has accepted it.
    let copied = unsafe {
        OpenClipboard(None).and_then(|()| {
            let done = EmptyClipboard().and_then(|()| GlobalAlloc(GMEM_MOVEABLE, data.len())).and_then(|memory| {
                let to = GlobalLock(memory);
                if to.is_null() {
                    let _ = GlobalFree(Some(memory));
                    return Err(windows::core::Error::from_thread());
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), to.cast(), data.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(memory.0))).map(drop).inspect_err(|_| {
                    let _ = GlobalFree(Some(memory));
                })
            });
            let _ = CloseClipboard();
            done
        })
    };
    if let Err(e) = &copied {
        log::warn!("clipboard: {e}");
    }
    copied.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmaps_are_upside_down_and_padded() {
        let d = dib(&Shot { width: 1, height: 2, rgb: vec![1, 2, 3, 4, 5, 6] });
        assert_eq!(d.len(), 40 + 2 * 4);
        assert_eq!(d[40..], [6, 5, 4, 0, 3, 2, 1, 0]);
    }

    #[test]
    fn the_system_answers() {
        assert!(config().is_some_and(|p| p.is_absolute()));
        assert!(state().is_some_and(|p| p.is_absolute()));
        assert!(!locale().is_empty());
    }
}
