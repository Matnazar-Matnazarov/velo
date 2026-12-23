//! Text subtitles: SubRip (.srt) and WebVTT (.vtt) files next to the video,
//! and the text tracks inside Matroska and MP4 files.

use std::path::{Path, PathBuf};

use velo_core::{Codec, Micros, Packet};

#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: Micros,
    pub end: Micros,
    pub text: String,
}

#[derive(Default)]
pub struct Subtitles {
    cues: Vec<Cue>,
    pub name: String,
}

/// `HH:MM:SS,mmm` or `MM:SS.mmm`.
fn time(s: &str) -> Option<Micros> {
    let s = s.trim().replace(',', ".");
    let (hms, ms) = s.split_once('.').unwrap_or((&s, "0"));
    let parts: Vec<i64> = hms.split(':').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    let secs = match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        _ => return None,
    };
    let ms: String = ms.chars().take_while(|c| c.is_ascii_digit()).collect();
    let frac = format!("{ms:0<3}")[..3].parse::<i64>().ok()?;
    Some(secs * 1_000_000 + frac * 1000)
}

/// Drops markup like `<i>`, `{\an8}` and keeps the words.
fn clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut depth = (0, 0);
    for c in line.chars() {
        match c {
            '<' => depth.0 += 1,
            '>' if depth.0 > 0 => depth.0 -= 1,
            '{' => depth.1 += 1,
            '}' if depth.1 > 0 => depth.1 -= 1,
            _ if depth == (0, 0) => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").trim().to_string()
}

/// Shown this long when the file does not say.
const DEFAULT_CUE: Micros = 3_000_000;

/// Text of a subtitle packet from inside a video file.
pub fn cue_from_packet(codec: Codec, p: &Packet) -> Option<Cue> {
    let body = match codec {
        // Two bytes of length, the text, then styling.
        Codec::MovText => {
            let n = u16::from_be_bytes([*p.data.first()?, *p.data.get(1)?]) as usize;
            p.data.get(2..2 + n)?
        }
        _ => &p.data,
    };
    let text = String::from_utf8_lossy(body);
    let text = match codec {
        // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text
        Codec::Ass => text.splitn(9, ',').nth(8)?.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " "),
        _ => text.into_owned(),
    };
    let lines: Vec<String> = text.trim_end_matches('\0').lines().map(clean).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    let duration = if p.duration > 0 { p.duration } else { DEFAULT_CUE };
    Some(Cue { start: p.pts, end: p.pts + duration, text: lines.join("\n") })
}

pub fn is_subtitle(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "srt" | "vtt"))
}

impl Subtitles {
    pub fn named(name: String) -> Self {
        Self { cues: Vec::new(), name }
    }

    /// Adds a cue read from the video. Cues come again after a seek back;
    /// ones already known are ignored.
    pub fn add(&mut self, cue: Cue) {
        let i = self.cues.partition_point(|c| c.start < cue.start);
        if !self.cues[i..].iter().take_while(|c| c.start == cue.start).any(|c| c.text == cue.text) {
            self.cues.insert(i, cue);
        }
    }

    pub fn parse(text: &str) -> Self {
        let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
        let mut cues = Vec::new();
        for block in text.split("\n\n") {
            let mut lines = block.lines().map(str::trim_end).filter(|l| !l.is_empty()).peekable();
            // Skip the cue number / identifier / WEBVTT header up to the timing line.
            let timing = loop {
                match lines.next() {
                    Some(l) if l.contains("-->") => break Some(l),
                    Some(_) => continue,
                    None => break None,
                }
            };
            let Some(timing) = timing else { continue };
            let Some((a, b)) = timing.split_once("-->") else { continue };
            // VTT may put settings after the end time.
            let b = b.split_whitespace().next().unwrap_or("");
            let (Some(start), Some(end)) = (time(a), time(b)) else { continue };
            let body: Vec<String> = lines.map(clean).filter(|l| !l.is_empty()).collect();
            if !body.is_empty() && end > start {
                cues.push(Cue { start, end, text: body.join("\n") });
            }
        }
        cues.sort_by_key(|c| c.start);
        Self { cues, name: String::new() }
    }

    pub fn load(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        // Most files are UTF-8; old ones are often Windows-1251/1252. Fall
        // back to a lossless Latin-1 reading rather than refusing them.
        let text = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
        };
        let mut s = Self::parse(&text);
        if s.cues.is_empty() {
            return None;
        }
        s.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Some(s)
    }

    /// Subtitle files next to `video`: same stem, optionally with a language
    /// tag (`film.uz.srt`). Exact-stem matches come first.
    pub fn find_for(video: &Path) -> Vec<PathBuf> {
        let (Some(dir), Some(stem)) = (video.parent(), video.file_stem()) else { return Vec::new() };
        let stem = stem.to_string_lossy();
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let name = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // "ep1" must not pick up "ep10.srt".
                let rest = name.strip_prefix(stem.as_ref());
                is_subtitle(p) && rest.is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric()))
            })
            .collect();
        found.sort_by_cached_key(|p| (p.as_os_str().len(), p.clone()));
        found
    }

    /// Text shown at `t`, if any.
    pub fn at(&self, t: Micros) -> Option<&str> {
        let i = self.cues.partition_point(|c| c.start <= t);
        // Cues may overlap; look back a little for one still running.
        self.cues[..i].iter().rev().take(4).find(|c| t < c.end).map(|c| c.text.as_str())
    }

    pub fn len(&self) -> usize {
        self.cues.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT: &str = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Salom</i>, dunyo!\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n{\\an8}Ikkinchi\r\nqator\r\n\r\n";

    #[test]
    fn parses_srt() {
        let s = Subtitles::parse(SRT);
        assert_eq!(s.len(), 2);
        assert_eq!(s.at(1_500_000), Some("Salom, dunyo!"));
        assert_eq!(s.at(2_600_000), None);
        assert_eq!(s.at(3_000_000), Some("Ikkinchi\nqator"));
        assert_eq!(s.at(0), None);
    }

    fn packet(data: &[u8]) -> Packet {
        Packet { stream: 2, pts: 1_000_000, dts: 0, duration: 2_000_000, keyframe: true, data: data.to_vec() }
    }

    #[test]
    fn reads_cues_from_packets() {
        let ass = cue_from_packet(Codec::Ass, &packet(b"3,0,Default,,0,0,0,,{\\i1}Salom, dunyo\\Nikki")).unwrap();
        assert_eq!(ass.text, "Salom, dunyo\nikki");
        assert_eq!((ass.start, ass.end), (1_000_000, 3_000_000));
        let mov = cue_from_packet(Codec::MovText, &packet(b"\x00\x05Salom\x00\x00\x00\x0cstyl")).unwrap();
        assert_eq!(mov.text, "Salom");
        // Empty (MP4 marks gaps this way) and cut-off packets.
        assert_eq!(cue_from_packet(Codec::MovText, &packet(b"\x00\x00")), None);
        assert_eq!(cue_from_packet(Codec::MovText, &packet(b"\x00\x09Sa")), None);
        assert_eq!(cue_from_packet(Codec::Ass, &packet(b"3,0,Default")), None);
    }

    #[test]
    fn cues_seen_again_after_a_seek_are_not_doubled() {
        let mut s = Subtitles::named("t".into());
        let cue = |start, text: &str| Cue { start, end: start + 10, text: text.into() };
        for c in [cue(50, "b"), cue(10, "a"), cue(50, "b"), cue(50, "c"), cue(10, "a")] {
            s.add(c);
        }
        assert_eq!(s.cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["a", "c", "b"]);
    }

    #[test]
    fn finds_files_of_this_video_only() {
        let dir = std::env::temp_dir().join(format!("velo-subs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["ep1.mp4", "ep1.uz.srt", "ep1.srt", "ep10.srt", "ep1.txt", "ep1_en.VTT"] {
            std::fs::write(dir.join(n), "").unwrap();
        }
        let names: Vec<_> = Subtitles::find_for(&dir.join("ep1.mp4"))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["ep1.srt", "ep1.uz.srt", "ep1_en.VTT"]);
    }

    #[test]
    fn parses_vtt() {
        let s = Subtitles::parse("WEBVTT\n\n00:01.200 --> 00:02.000 align:start\nHello &amp; bye\n");
        assert_eq!(s.at(1_500_000), Some("Hello & bye"));
    }
}
