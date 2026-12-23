//! What plays next: the videos of a folder, the repeat mode and shuffle.
//! Pure decisions, no I/O apart from listing the folder.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::library;

/// What happens when a video ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    /// Go on with the next one; stop after the last.
    #[default]
    Next,
    /// Go on with the next one; after the last start over.
    All,
    /// The same video again and again.
    One,
    /// Stop.
    Stop,
}

impl Repeat {
    pub const ALL: [Repeat; 4] = [Repeat::Next, Repeat::All, Repeat::One, Repeat::Stop];

    pub fn key(self) -> &'static str {
        match self {
            Repeat::Next => "next",
            Repeat::All => "all",
            Repeat::One => "one",
            Repeat::Stop => "stop",
        }
    }

    /// Short name, for the settings panel.
    pub fn label(self) -> &'static str {
        match self {
            Repeat::Next => "Ketma-ket",
            Repeat::All => "Hammasi",
            Repeat::One => "Bittasi",
            Repeat::Stop => "To\u{2018}xtash",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Repeat::Next => "Ketma-ket ijro",
            Repeat::All => "Hammasini takrorlash",
            Repeat::One => "Bitta videoni takrorlash",
            Repeat::Stop => "Video tugagach to\u{2018}xtash",
        }
    }

    pub fn cycle(self) -> Self {
        let i = Self::ALL.iter().position(|&r| r == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum After {
    Replay,
    Play(PathBuf),
    Stop,
}

#[derive(Default)]
pub struct Playlist {
    items: Vec<PathBuf>,
    /// Index in `items` of the video playing.
    at: Option<usize>,
    /// Order to play in when shuffled: a permutation of the indices.
    order: Option<Vec<usize>>,
    /// Folder the items came from and when it last changed.
    source: Option<(PathBuf, Option<SystemTime>)>,
}

/// Small generator (xorshift); a shuffle needs no better randomness.
struct Rng(u64);

impl Rng {
    fn new() -> Self {
        let t = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
        Self(t | 1)
    }
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

impl Playlist {
    /// Makes `file` the current one, listing its folder unless that is
    /// already known and unchanged (so a shuffled order survives).
    pub fn open(&mut self, file: &Path) {
        let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let look = if dir.as_os_str().is_empty() { Path::new(".") } else { &dir };
        let source = (dir.clone(), std::fs::metadata(look).and_then(|m| m.modified()).ok());
        if self.source.as_ref() != Some(&source) || source.1.is_none() {
            self.set_items(library::folder(file));
            self.source = Some(source);
        }
        self.at = library::index_of(&self.items, file);
        if self.at.is_none() {
            // Not a known video type, but it is what the user opened.
            let mut items = std::mem::take(&mut self.items);
            items.push(file.to_path_buf());
            self.set_items(items);
            self.at = Some(self.items.len() - 1);
        }
    }

    fn set_items(&mut self, items: Vec<PathBuf>) {
        let shuffled = self.order.is_some();
        self.items = items;
        self.order = None;
        self.set_shuffle(shuffled);
    }

    pub fn items(&self) -> &[PathBuf] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn at(&self) -> Option<usize> {
        self.at
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if !on {
            self.order = None;
        } else if self.order.is_none() {
            let mut order: Vec<usize> = (0..self.items.len()).collect();
            let mut rng = Rng::new();
            for i in (1..order.len()).rev() {
                order.swap(i, rng.below(i + 1));
            }
            // The current video comes first, so every other one still plays.
            if let Some(k) = self.at.and_then(|at| order.iter().position(|&x| x == at)) {
                order.swap(0, k);
            }
            self.order = Some(order);
        }
    }

    /// The video `dir` places away (1 = next, -1 = previous) in playing order.
    pub fn neighbour(&self, dir: isize, wrap: bool) -> Option<PathBuf> {
        let n = self.items.len() as isize;
        let at = self.at?;
        let place = match &self.order {
            Some(o) => o.iter().position(|&x| x == at)?,
            None => at,
        };
        let mut to = place as isize + dir;
        if wrap {
            to = to.rem_euclid(n);
        }
        if !(0..n).contains(&to) {
            return None;
        }
        let i = self.order.as_ref().map_or(to as usize, |o| o[to as usize]);
        Some(self.items[i].clone())
    }

    pub fn after_end(&self, repeat: Repeat) -> After {
        match repeat {
            Repeat::One => After::Replay,
            Repeat::Stop => After::Stop,
            Repeat::All if self.items.len() <= 1 => After::Replay,
            Repeat::All => self.neighbour(1, true).map_or(After::Stop, After::Play),
            Repeat::Next => self.neighbour(1, false).map_or(After::Stop, After::Play),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(n: usize, at: usize) -> Playlist {
        Playlist { items: (0..n).map(|i| PathBuf::from(format!("{i}"))).collect(), at: Some(at), ..Default::default() }
    }

    fn play(i: usize) -> After {
        After::Play(PathBuf::from(format!("{i}")))
    }

    #[test]
    fn what_follows_the_end() {
        assert_eq!(list(3, 0).after_end(Repeat::Next), play(1));
        assert_eq!(list(3, 2).after_end(Repeat::Next), After::Stop);
        assert_eq!(list(3, 1).after_end(Repeat::All), play(2));
        assert_eq!(list(3, 2).after_end(Repeat::All), play(0));
        assert_eq!(list(1, 0).after_end(Repeat::All), After::Replay);
        assert_eq!(list(3, 1).after_end(Repeat::One), After::Replay);
        assert_eq!(list(3, 1).after_end(Repeat::Stop), After::Stop);
        assert_eq!(Playlist::default().after_end(Repeat::Next), After::Stop);
    }

    #[test]
    fn previous_and_wrapping() {
        assert_eq!(list(3, 0).neighbour(-1, false), None);
        assert_eq!(list(3, 0).neighbour(-1, true), Some(PathBuf::from("2")));
        assert_eq!(list(3, 1).neighbour(-1, false), Some(PathBuf::from("0")));
    }

    #[test]
    fn shuffle_plays_every_video_once_starting_from_the_current() {
        let mut l = list(20, 7);
        l.set_shuffle(true);
        let mut seen = vec![7];
        while let After::Play(p) = l.after_end(Repeat::Next) {
            let i: usize = p.to_str().unwrap().parse().unwrap();
            seen.push(i);
            l.at = Some(i);
        }
        assert_eq!(seen.len(), 20);
        seen.sort_unstable();
        assert_eq!(seen, (0..20).collect::<Vec<_>>());
        l.set_shuffle(false);
        l.at = Some(3);
        assert_eq!(l.after_end(Repeat::Next), play(4));
    }

    #[test]
    fn repeat_cycles_through_every_mode() {
        let mut r = Repeat::Next;
        for want in [Repeat::All, Repeat::One, Repeat::Stop, Repeat::Next] {
            r = r.cycle();
            assert_eq!(r, want);
        }
    }

    #[test]
    fn a_shuffled_order_survives_moving_within_the_folder() {
        let dir = std::env::temp_dir().join(format!("velo-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..12 {
            std::fs::write(dir.join(format!("v{i}.mp4")), "").unwrap();
        }
        let mut l = Playlist::default();
        l.set_shuffle(true);
        l.open(&dir.join("v3.mp4"));
        let order = l.order.clone();
        l.open(&dir.join("v5.mp4"));
        assert_eq!(l.order, order);
        assert_eq!(l.at(), Some(5));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
