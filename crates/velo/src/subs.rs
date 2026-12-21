//! External text subtitles: SubRip (.srt) and WebVTT (.vtt).

use std::path::{Path, PathBuf};

use velo_core::Micros;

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

impl Subtitles {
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
    pub fn find_for(video: &Path) -> Option<PathBuf> {
        let dir = video.parent()?;
        let stem = video.file_stem()?.to_string_lossy().into_owned();
        let mut found: Vec<PathBuf> = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                let ext = p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                matches!(ext.as_deref(), Some("srt" | "vtt")) && name.starts_with(&stem)
            })
            .collect();
        found.sort_by_key(|p| p.file_stem().map(|s| s.len()).unwrap_or(0));
        found.into_iter().next()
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

    #[test]
    fn parses_vtt() {
        let s = Subtitles::parse("WEBVTT\n\n00:01.200 --> 00:02.000 align:start\nHello &amp; bye\n");
        assert_eq!(s.at(1_500_000), Some("Hello & bye"));
    }
}
