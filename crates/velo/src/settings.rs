//! User settings, kept in `$XDG_CONFIG_HOME/velo/settings.conf` as
//! `key = value` lines. Unknown keys and bad values are ignored, so an old
//! or hand-edited file never stops the player from starting.

use std::path::PathBuf;

use crate::lang::{Lang, t};
use crate::playlist::Repeat;

/// How seeks by keyboard land.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekMode {
    /// Exact, unless that would take noticeably long (long keyframe
    /// intervals, 4K); then the nearest keyframe in the seek direction.
    Auto,
    /// Always the exact time.
    Precise,
    /// Always a keyframe: instant, but lands up to a few seconds off.
    Fast,
}

impl SeekMode {
    pub const ALL: [SeekMode; 3] = [SeekMode::Auto, SeekMode::Precise, SeekMode::Fast];

    fn key(self) -> &'static str {
        match self {
            SeekMode::Auto => "auto",
            SeekMode::Precise => "precise",
            SeekMode::Fast => "fast",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SeekMode::Auto => t().seek_auto,
            SeekMode::Precise => t().seek_exact,
            SeekMode::Fast => t().seek_fast,
        }
    }
}

pub const SHORT_STEPS: [u32; 5] = [3, 5, 10, 15, 30];
pub const LONG_STEPS: [u32; 5] = [10, 30, 60, 120, 300];
pub const VOLUME_STEPS: [u32; 3] = [2, 5, 10];
/// Subtitle sizes in percent of the normal one.
pub const SUB_SIZES: [u32; 4] = [75, 100, 130, 170];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Seconds for ←/→.
    pub seek_short: u32,
    /// Seconds for Shift+←/→ and j/l.
    pub seek_long: u32,
    pub seek_mode: SeekMode,
    /// Percent per ↑/↓ or wheel notch.
    pub volume_step: u32,
    /// Last volume, restored on start (1.0 = 100 %).
    pub volume: f32,
    pub repeat: Repeat,
    pub shuffle: bool,
    /// Percent of the normal subtitle size.
    pub sub_size: u32,
    /// Dark box behind subtitles instead of an outline.
    pub sub_box: bool,
    /// Show the time left instead of the length.
    pub remaining: bool,
    /// Language of the interface; `None` follows the system.
    pub language: Option<Lang>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { seek_short: 5, seek_long: 30, seek_mode: SeekMode::Auto, volume_step: 5, volume: 1.0, repeat: Repeat::Next, shuffle: false, sub_size: 100, sub_box: false, remaining: false, language: None }
    }
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("velo").join("settings.conf"))
}

impl Settings {
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Self {
        // A file that does not mention the language is from when there was
        // only Uzbek: whoever has it is used to that.
        let mut s = Self { language: Some(Lang::Uz), ..Self::default() };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let secs = |v: &str| v.trim_end_matches('s').trim().parse::<u32>().ok().filter(|n| (1..=3600).contains(n));
            match k {
                "seek_short" => s.seek_short = secs(v).unwrap_or(s.seek_short),
                "seek_long" => s.seek_long = secs(v).unwrap_or(s.seek_long),
                "seek_mode" => {
                    if let Some(m) = SeekMode::ALL.into_iter().find(|m| m.key() == v) {
                        s.seek_mode = m;
                    }
                }
                "volume_step" => {
                    s.volume_step = v.parse().ok().filter(|n| (1..=50).contains(n)).unwrap_or(s.volume_step)
                }
                "volume" => {
                    s.volume = v.parse().ok().filter(|f: &f32| f.is_finite() && (0.0..=velo_audio::MAX_VOLUME).contains(f)).unwrap_or(s.volume)
                }
                "repeat" => {
                    if let Some(r) = Repeat::ALL.into_iter().find(|r| r.key() == v) {
                        s.repeat = r;
                    }
                }
                "language" => s.language = Lang::ALL.into_iter().find(|l| l.key() == v),
                "shuffle" => s.shuffle = v == "yes",
                "remaining" => s.remaining = v == "yes",
                "sub_box" => s.sub_box = v == "yes",
                "sub_size" => s.sub_size = v.parse().ok().filter(|n| (50..=300).contains(n)).unwrap_or(s.sub_size),
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        format!(
            "# velo settings\nseek_short = {}\nseek_long = {}\nseek_mode = {}\nvolume_step = {}\nvolume = {:.2}\n\
             repeat = {}\nshuffle = {}\nsub_size = {}\nsub_box = {}\nremaining = {}\nlanguage = {}\n",
            self.seek_short,
            self.seek_long,
            self.seek_mode.key(),
            self.volume_step,
            self.volume,
            self.repeat.key(),
            if self.shuffle { "yes" } else { "no" },
            self.sub_size,
            if self.sub_box { "yes" } else { "no" },
            if self.remaining { "yes" } else { "no" },
            self.language.map_or("auto", Lang::key)
        )
    }

    /// Writes the file atomically (temp file + rename). Errors are logged:
    /// losing a preference must not interrupt playback.
    pub fn save(&self) {
        let Some(p) = path() else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = p.with_extension("conf.tmp");
            std::fs::write(&tmp, self.to_text())?;
            std::fs::rename(&tmp, &p)
        };
        if let Err(e) = write() {
            log::warn!("settings not saved: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings { seek_short: 10, seek_long: 60, seek_mode: SeekMode::Fast, volume_step: 2, volume: 0.75, repeat: Repeat::One, shuffle: true, sub_size: 130, sub_box: true, remaining: true, language: Some(Lang::Ru) };
        assert_eq!(Settings::parse(&s.to_text()), s);
        let s = Settings::default();
        assert_eq!(Settings::parse(&s.to_text()), s, "follows the system");
    }

    #[test]
    fn bad_values_fall_back_to_defaults() {
        let s = Settings::parse("seek_short = -3\nseek_mode = warp\nvolume = 9\nnonsense\nrepeat = twice\nsub_size = 9000\nseek_long = 15s\n");
        assert_eq!(s.seek_short, 5);
        assert_eq!(s.seek_mode, SeekMode::Auto);
        assert_eq!(s.volume, 1.0);
        assert_eq!(s.repeat, Repeat::Next);
        assert_eq!(s.sub_size, 100);
        assert_eq!(s.seek_long, 15);
        assert_eq!(s.language, Some(Lang::Uz), "a file from before there was a choice");
    }
}
