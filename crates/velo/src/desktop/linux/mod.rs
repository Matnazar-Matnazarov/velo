//! Linux: D-Bus services, the XDG folders and the clipboard programs.

mod dialog;
mod inhibit;
mod media;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use velo_render::Shot;
use winit::platform::wayland::WindowAttributesExtWayland;
use winit::window::WindowAttributes;

pub use dialog::pick_videos;
pub use inhibit::Inhibitor;
pub use media::MediaControls;

/// Before anything else in `main`.
pub fn prepare() {}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// An XDG folder: the variable if it holds an absolute path, else its default
/// place in the home folder.
fn xdg(variable: &str, default: &str) -> Option<PathBuf> {
    let set = std::env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute());
    set.or_else(|| home().map(|h| h.join(default)))
}

/// Where programs keep their settings.
pub fn config() -> Option<PathBuf> {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// Where programs keep what they remember between runs.
pub fn state() -> Option<PathBuf> {
    xdg("XDG_STATE_HOME", ".local/state")
}

/// The user's picture folder: `XDG_PICTURES_DIR` from `user-dirs.dirs`, else
/// `~/Pictures`.
pub fn pictures() -> Option<PathBuf> {
    let home = home()?;
    let text = std::fs::read_to_string(config()?.join("user-dirs.dirs"));
    Some(text.ok().and_then(|t| parse_user_dirs(&t, &home)).unwrap_or_else(|| home.join("Pictures")))
}

/// The folders with fonts in them.
pub fn fonts() -> Vec<PathBuf> {
    let shared = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let shared = shared.split(':').filter(|d| d.starts_with('/')).map(|d| Path::new(d).join("fonts"));
    let usual = [
        "/usr/share/fonts",
        "/usr/local/share/fonts",
        // Of NixOS, and of the system around a Flatpak.
        "/run/current-system/sw/share/X11/fonts",
        "/run/host/fonts",
    ];
    let own = [xdg("XDG_DATA_HOME", ".local/share").map(|d| d.join("fonts")), home().map(|h| h.join(".fonts"))];
    let usual = usual.map(PathBuf::from).into_iter();
    let mut all: Vec<PathBuf> = usual.chain(shared).chain(own.into_iter().flatten()).collect();
    all.sort();
    all.dedup();
    all
}

fn parse_user_dirs(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text.lines().find_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR="))?.trim().trim_matches('"');
    match value.strip_prefix("$HOME") {
        Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
        None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
    }
}

/// `/home/me/x` as `~/x`.
pub fn short_path(path: String) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    match path.strip_prefix(&home) {
        Some(rest) if !home.is_empty() && rest.starts_with('/') => format!("~{rest}"),
        _ => path,
    }
}

/// The address of a file for other programs; empty when it has none.
pub fn file_url(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::fs::canonicalize(path) else { return String::new() };
    let mut url = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        match b {
            b'/' | b'-' | b'.' | b'_' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

/// The file an address like that is for.
pub fn file_path(url: &str) -> Option<PathBuf> {
    dialog::file_path(url)
}

/// The locale the user runs programs in, such as `ru_RU.UTF-8`.
pub fn locale() -> String {
    let set = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(set).unwrap_or_default()
}

/// Ties the window to the desktop entry, for its icon and name.
pub fn dress(window: WindowAttributes) -> WindowAttributes {
    window.with_name("velo", "velo")
}

/// Whether windows are laid out by the compositor, which then has no use for
/// buttons that minimize or maximize.
pub fn tiles_windows() -> bool {
    is_tiling(&std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())
}

fn is_tiling(desktop: &str) -> bool {
    const TILING: [&str; 9] = ["niri", "sway", "hyprland", "river", "i3", "bspwm", "dwl", "qtile", "awesome"];
    desktop.split(':').any(|d| TILING.iter().any(|t| d.eq_ignore_ascii_case(t)))
}

/// What is on the clipboard, if it is text.
pub fn clipboard_text() -> Option<String> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (program, args): (_, &[&str]) = if wayland {
        ("wl-paste", &["--no-newline", "--type", "text"])
    } else {
        ("xclip", &["-selection", "clipboard", "-o"])
    };
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let out = out.inspect_err(|e| log::warn!("{program}: {e}")).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Puts the picture, already saved as `png`, on the clipboard. The helper programs stay behind to hand it
/// out, so it survives closing the player. `false` when none is installed.
pub fn copy_picture(_shot: &Shot, png: &Path) -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (program, args): (_, &[&str]) = if wayland {
        ("wl-copy", &["--type", "image/png"])
    } else {
        ("xclip", &["-selection", "clipboard", "-t", "image/png"])
    };
    let Ok(file) = std::fs::File::open(png) else { return false };
    match Command::new(program).args(args).stdin(file).stdout(Stdio::null()).stderr(Stdio::null()).status() {
        Ok(s) => s.success(),
        Err(e) => {
            log::debug!("{program}: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_folder_from_user_dirs() {
        let p = |t: &str| parse_user_dirs(t, Path::new("/home/a"));
        assert_eq!(p("# x\nXDG_PICTURES_DIR=\"$HOME/Rasmlar\"\n"), Some("/home/a/Rasmlar".into()));
        assert_eq!(p("XDG_PICTURES_DIR=\"/data/pics\""), Some("/data/pics".into()));
        assert_eq!(p("XDG_MUSIC_DIR=\"$HOME/M\""), None);
    }

    /// Media controls of the desktop read these addresses.
    #[test]
    fn addresses_lead_back_to_the_file() {
        let path = std::env::temp_dir().join(format!("velo 100% #1? кино {}.mp4", std::process::id()));
        std::fs::write(&path, "").unwrap();
        let url = file_url(&path);
        let back = file_path(&url);
        let real = std::fs::canonicalize(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(url.is_ascii() && !url.contains([' ', '#', '?']), "{url}");
        assert_eq!(back, Some(real));
    }

    #[test]
    fn tiling_desktops() {
        assert!(is_tiling("niri") && is_tiling("sway:wlroots") && is_tiling("Hyprland"));
        assert!(!is_tiling("ubuntu:GNOME") && !is_tiling("KDE") && !is_tiling(""));
    }
}
