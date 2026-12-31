//! Where the user is: last positions to resume from, and the neighbouring
//! videos in the same folder (the implicit playlist).

use std::path::{Path, PathBuf};

use velo_core::Micros;

use crate::store;

const MAX_ENTRIES: usize = 300;
/// The endings of files with video that Velo reads.
const VIDEO_EXT: [&str; 14] =
    ["mp4", "m4v", "mkv", "webm", "mov", "mk3d", "mp4v", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "m2t"];

fn state_file() -> Option<PathBuf> {
    state_path("positions")
}

fn state_path(name: &str) -> Option<PathBuf> {
    Some(crate::desktop::state()?.join("velo").join(name))
}

/// What a video is called: the name of its file, also when it is on a server.
pub fn name(path: &Path) -> String {
    match velo_demux::address(path) {
        Some(url) => url.name(),
        None => path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// Where it is: the name of the folder or of the server.
pub fn place(path: &Path) -> String {
    match velo_demux::address(path) {
        Some(url) => url.host,
        None => path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// Recently opened videos, newest first, one path per line.
#[derive(Default)]
pub struct Recent {
    paths: Vec<PathBuf>,
}

impl Recent {
    const KEEP: usize = 30;

    pub fn load() -> Self {
        Self::parse(&state_path("recent").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default())
    }

    fn parse(text: &str) -> Self {
        Self { paths: text.lines().filter(|l| !l.is_empty()).map(PathBuf::from).take(Self::KEEP).collect() }
    }

    /// Moves `path` to the front and saves.
    pub fn touch(path: &Path) {
        let Some(file) = state_path("recent") else { return };
        let change = |old: &str| {
            let mut new = Self::parse(old);
            new.put_first(path);
            new.to_text()
        };
        if let Err(e) = store::update(&file, change) {
            log::warn!("recent list not saved: {e}");
        }
    }

    fn put_first(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
        self.paths.insert(0, path.to_path_buf());
        self.paths.truncate(Self::KEEP);
    }

    fn to_text(&self) -> String {
        let writable = self.paths.iter().filter(|p| !p.to_string_lossy().contains('\n'));
        writable.map(|p| format!("{}\n", p.display())).collect()
    }

    /// Up to `n` entries whose files still exist. Servers are not asked.
    pub fn existing(&self, n: usize) -> Vec<PathBuf> {
        self.paths.iter().filter(|p| velo_demux::address(p).is_some() || p.is_file()).take(n).cloned().collect()
    }
}

/// Saved playback positions, newest first: `micros<TAB>path` per line.
#[derive(Default)]
pub struct Positions {
    entries: Vec<(Micros, PathBuf)>,
}

impl Positions {
    pub fn load() -> Self {
        let text = state_file().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        Self::parse(&text)
    }

    fn parse(text: &str) -> Self {
        let entries = text
            .lines()
            .filter_map(|l| {
                let (t, p) = l.split_once('\t')?;
                Some((t.parse().ok()?, PathBuf::from(p)))
            })
            .take(MAX_ENTRIES)
            .collect();
        Self { entries }
    }

    pub fn get(&self, path: &Path) -> Option<Micros> {
        self.entries.iter().find(|(_, p)| p == path).map(|&(t, _)| t)
    }

    /// Remembers `pos` for `path`, or forgets it when there is nothing worth
    /// resuming (short videos, the very start, the last seconds).
    fn set(&mut self, path: &Path, pos: Micros, duration: Option<Micros>) {
        self.entries.retain(|(_, p)| p != path);
        let worth = match duration {
            Some(d) => d >= 120_000_000 && pos >= 15_000_000 && pos <= d - 20_000_000,
            None => pos >= 15_000_000,
        };
        if worth {
            self.entries.insert(0, (pos, path.to_path_buf()));
            self.entries.truncate(MAX_ENTRIES);
        }
    }

    fn to_text(&self) -> String {
        self.entries
            .iter()
            .filter(|(_, p)| !p.to_string_lossy().contains('\n'))
            .map(|(t, p)| format!("{t}\t{}\n", p.display()))
            .collect()
    }

    /// Does what `set` does to the saved positions.
    pub fn save(path: &Path, pos: Micros, duration: Option<Micros>) {
        let Some(file) = state_file() else { return };
        let change = |old: &str| {
            let mut new = Self::parse(old);
            new.set(path, pos, duration);
            new.to_text()
        };
        if let Err(e) = store::update(&file, change) {
            log::warn!("positions not saved: {e}");
        }
    }
}

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| VIDEO_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

/// Orders names the way people expect: "2" before "10".
fn natural_key(s: &str) -> Vec<(u8, u64, String)> {
    let mut out = Vec::new();
    let mut digits = String::new();
    let mut text = String::new();
    for c in s.chars().chain(std::iter::once('\0')) {
        if c.is_ascii_digit() {
            if !text.is_empty() {
                out.push((1, 0, std::mem::take(&mut text).to_lowercase()));
            }
            digits.push(c);
        } else {
            if !digits.is_empty() {
                out.push((0, digits.parse().unwrap_or(u64::MAX), String::new()));
                digits.clear();
            }
            if c != '\0' {
                text.push(c);
            }
        }
    }
    if !text.is_empty() {
        out.push((1, 0, text.to_lowercase()));
    }
    out
}

/// The videos in `file`'s folder, in natural name order.
pub fn folder(file: &Path) -> Vec<PathBuf> {
    let Some(dir) = file.parent() else { return vec![file.to_path_buf()] };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| is_video(p) && p.is_file())
                .filter(|p| !p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.')))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_cached_key(|p| natural_key(&p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    v
}

/// Index of `file` in `list` (compared after canonicalising).
pub fn index_of(list: &[PathBuf], file: &Path) -> Option<usize> {
    // Nearly always the very same path; canonicalising touches the disk once
    // per entry, which is slow for large folders on network drives.
    if let Some(i) = list.iter().position(|p| p == file) {
        return Some(i);
    }
    let want = std::fs::canonicalize(file).ok()?;
    list.iter().position(|p| std::fs::canonicalize(p).ok().as_deref() == Some(want.as_path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["ep10.mp4", "ep2.mp4", "Ep1.mp4", "b.mkv"];
        v.sort_by_cached_key(|s| natural_key(s));
        assert_eq!(v, ["b.mkv", "Ep1.mp4", "ep2.mp4", "ep10.mp4"]);
    }

    #[test]
    fn recent_videos_come_first_and_once() {
        let mut r = Recent::parse("/a.mp4\n/b.mp4\n");
        r.put_first(Path::new("/b.mp4"));
        r.put_first(Path::new("/c.mp4"));
        assert_eq!(r.to_text(), "/c.mp4\n/b.mp4\n/a.mp4\n");
    }

    #[test]
    fn positions_keep_only_useful_entries() {
        let mut p = Positions::default();
        let d = Some(600_000_000);
        p.set(Path::new("/a.mp4"), 90_000_000, d);
        p.set(Path::new("/b.mp4"), 5_000_000, d); // too early
        p.set(Path::new("/c.mp4"), 590_000_000, d); // near the end
        p.set(Path::new("/d.mp4"), 50_000_000, Some(60_000_000)); // short clip
        assert_eq!(p.get(Path::new("/a.mp4")), Some(90_000_000));
        assert_eq!(p.get(Path::new("/b.mp4")), None);
        assert_eq!(p.get(Path::new("/c.mp4")), None);
        assert_eq!(p.get(Path::new("/d.mp4")), None);
        let again = Positions::parse(&p.to_text());
        assert_eq!(again.get(Path::new("/a.mp4")), Some(90_000_000));
        // Watching to the end forgets the entry.
        p.set(Path::new("/a.mp4"), 599_000_000, d);
        assert_eq!(p.get(Path::new("/a.mp4")), None);
    }
}
