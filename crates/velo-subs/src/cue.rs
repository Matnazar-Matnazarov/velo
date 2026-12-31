//! Text subtitles: SubRip (.srt), WebVTT (.vtt) and SubStation (.ass, .ssa)
//! files next to the video, and the text tracks inside Matroska and MP4 files.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use velo_core::{Codec, Micros, Packet};

use crate::files::Pictures;
use crate::fonts::Fonts;
use crate::image::Image;
use crate::style::{Script, entries, number};

/// Something that is said, or written on the picture, for a while.
#[derive(Clone, Debug)]
pub struct Cue {
    pub start: Micros,
    pub end: Micros,
    /// No two cues have the same.
    pub(crate) id: u64,
    pub(crate) line: Line,
}

/// What a cue says and how. The text has the marks of SubStation, also if it
/// comes from elsewhere.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub text: Box<str>,
    /// Only for SubStation; the others look as the viewer likes.
    pub ass: Option<Ass>,
    /// Instead of text.
    pub image: Option<Arc<Image>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ass {
    /// Its number in the file.
    pub order: u32,
    /// Higher ones lie on lower ones.
    pub layer: i32,
    pub style: Box<str>,
    /// Left, right and vertical; 0 for those of the style.
    pub margins: [f32; 3],
}

impl Cue {
    fn new(start: Micros, end: Micros, text: String, ass: Option<Ass>) -> Self {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let id = LAST.fetch_add(1, Ordering::Relaxed);
        Self {
            start,
            end,
            id,
            line: Line { text: text.into(), ass, image: None },
        }
    }

    /// Text as in a SubRip file.
    pub fn plain(start: Micros, end: Micros, text: &str) -> Option<Self> {
        Some(Self::new(start, end, marked(text)?, None))
    }

    pub(crate) fn image(start: Micros, end: Micros, image: Image) -> Self {
        let mut c = Self::new(start, end, String::new(), None);
        c.line.image = Some(image.into());
        c
    }

    /// The end of the picture before.
    pub(crate) fn nothing(at: Micros) -> Self {
        Self::new(at, at, String::new(), None)
    }

    /// Has the fonts looked for that it needs.
    pub fn prepare(&self, fonts: &Fonts) {
        fonts.prepare_for(&self.line.text);
    }

    /// What it says, without marks.
    pub fn words(&self) -> String {
        let words = ass_words(&self.line.text);
        let lines: Vec<&str> = words.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        lines.join("\n")
    }

    fn order(&self) -> (i32, Micros, u32) {
        let (layer, order) = self.line.ass.as_ref().map_or((0, 0), |a| (a.layer, a.order));
        (layer, self.start, order)
    }
}

#[derive(Default)]
pub struct Subtitles {
    /// By when they start.
    cues: Vec<Cue>,
    /// When the last of all cues up to each of them ends.
    until: Vec<Micros>,
    /// Whether they are pictures, of which one ends where the next begins.
    pictures: bool,
    /// Where those of a file come from.
    file: Option<Pictures>,
    /// For SubStation: what its cues have in common.
    pub(crate) script: Script,
    pub name: String,
}

/// `HH:MM:SS,mmm`, `MM:SS.mmm` or `H:MM:SS.cc`.
fn time(s: &str) -> Option<Micros> {
    let s = s.trim().replace(',', ".");
    let (hms, ms) = s.split_once('.').unwrap_or((&s, "0"));
    let mut secs = 0u32;
    let mut parts = 0;
    for p in hms.split(':') {
        secs = secs.checked_mul(60)?.checked_add(p.trim().parse().ok()?)?;
        parts += 1;
    }
    let ms: String = ms.chars().take_while(|c| c.is_ascii_digit()).collect();
    let frac = format!("{ms:0<3}")[..3].parse::<i64>().ok()?;
    (2..=3)
        .contains(&parts)
        .then_some(secs as i64 * 1_000_000 + frac * 1000)
}

/// Length of the markup at the start of `s`, if there is any: `<i>`, `</font>`,
/// `<v Anna>`, `<00:01.500>`, `{\an8}` or `{y:i}`. A lone `<` or `{` is text.
fn markup(s: &str) -> Option<usize> {
    let close = match s.as_bytes().first()? {
        b'<' => '>',
        b'{' => '}',
        _ => return None,
    };
    let inside = &s[1..s[1..].find([close, '\n'])? + 1];
    s[1 + inside.len()..].starts_with(close).then_some(())?;
    let mut c = inside.chars();
    let first = c.next()?;
    let is = match close {
        '>' => {
            first == '/'
                || first.is_alphabetic()
                || inside.chars().all(|c| c.is_ascii_digit() || matches!(c, ':' | '.'))
        }
        _ => first == '\\' || (first.is_ascii_alphabetic() && c.next() == Some(':')),
    };
    is.then_some(inside.len() + 2)
}

/// The mark of SubStation that does what `m` does, if anything.
fn mark_of(m: &str) -> String {
    let inside = &m[1..m.len() - 1];
    if m.starts_with('{') {
        // Where text stands and how it looks; other marks need a screen of a
        // size that only SubStation files have.
        let fine = |t: &&str| {
            let end = t
                .char_indices()
                .find(|&(i, c)| !(c.is_ascii_lowercase() || i == 0 && c == '1'))
                .map_or(t.len(), |c| c.0);
            ["an", "a", "i", "b", "u", "s", "c", "1c"].contains(&&t[..end])
        };
        return match inside {
            "y:i" | "Y:i" => "{\\i1}".into(),
            "y:b" | "Y:b" => "{\\b1}".into(),
            _ => inside
                .split('\\')
                .skip(1)
                .filter(fine)
                .map(|t| format!("{{\\{t}}}"))
                .collect(),
        };
    }
    let (off, name) = inside.strip_prefix('/').map_or((false, inside), |n| (true, n));
    let lower = name.to_ascii_lowercase();
    match lower.split([' ', '.']).next().unwrap_or_default() {
        n @ ("i" | "b" | "u" | "s") => format!("{{\\{n}{}}}", if off { "" } else { "1" }),
        "font" | "c" if off => "{\\c}".into(),
        "font" => {
            let value = lower.split_once("color=").map(|c| c.1.trim_start_matches(['"', '\'']));
            let value = value
                .and_then(|v| v.split(['"', '\'', ' ', '>']).next())
                .unwrap_or_default();
            color_mark(value)
        }
        // WebVTT: `<c.yellow>`.
        "c" => lower.split('.').skip(1).map(color_mark).collect(),
        _ => String::new(),
    }
}

/// The mark for `#rrggbb` or one of the usual names.
fn color_mark(name: &str) -> String {
    const NAMES: [(&str, u32); 13] = [
        ("white", 0xffffff),
        ("yellow", 0xffff00),
        ("red", 0xff0000),
        ("lime", 0x00ff00),
        ("green", 0x008000),
        ("cyan", 0x00ffff),
        ("aqua", 0x00ffff),
        ("blue", 0x0000ff),
        ("magenta", 0xff00ff),
        ("fuchsia", 0xff00ff),
        ("orange", 0xffa500),
        ("gray", 0x808080),
        ("black", 0x000000),
    ];
    let hex = name.trim_start_matches('#');
    let value = NAMES.iter().find(|n| n.0 == name).map(|n| n.1);
    match value.or_else(|| u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)) {
        Some(v) => format!("{{\\c&H{:02X}{:02X}{:02X}&}}", v & 255, v >> 8 & 255, v >> 16),
        None => String::new(),
    }
}

/// The text of a SubRip or WebVTT cue with the marks of SubStation; `None` if
/// it says nothing.
fn marked(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 8);
    let mut said = false;
    for line in text.lines() {
        let line = with_marks(line.trim());
        // Marks may stand on a line of their own.
        let empty = ass_words(&line).trim().is_empty();
        if !empty && said {
            out.push_str("\\N");
        }
        out.push_str(&line);
        said |= !empty;
    }
    said.then_some(out)
}

fn with_marks(line: &str) -> String {
    const NAMED: [(&str, &str); 6] = [
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&nbsp;", " "),
        ("&lrm;", ""),
        ("&rlm;", ""),
    ];
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if let Some(n) = markup(rest) {
            out.push_str(&mark_of(&rest[..n]));
            rest = &rest[n..];
        } else if let Some((name, text)) = NAMED.iter().find(|(name, _)| rest.starts_with(name)) {
            out.push_str(text);
            rest = &rest[name.len()..];
        } else {
            match c {
                '{' | '}' => out.extend(['\\', c]),
                // Nothing that comes after it makes it a mark then.
                '\\' => out.push_str("\\\u{2060}"),
                _ => out.push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// The words of a SubStation line, without styling, comments and drawings.
fn ass_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut drawing = false;
    let mut rest = text;
    while let Some(at) = next_marks(rest) {
        let Some(end) = rest[at..].find('}') else { break };
        if !drawing {
            out.push_str(&rest[..at]);
        }
        // `\p1` starts shapes made of numbers, `\p0` ends them.
        for tag in rest[at + 1..at + end].split('\\') {
            if let Some(scale) = tag.strip_prefix('p').and_then(|n| n.trim().parse::<u32>().ok()) {
                drawing = scale > 0;
            }
        }
        rest = &rest[at + end + 1..];
    }
    if !drawing {
        out.push_str(rest);
    }
    let out = out.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
    out.replace("\\{", "{").replace("\\}", "}").replace('\u{2060}', "")
}

/// Where the next marks in curly brackets begin. A bracket after a backslash
/// is just a bracket.
pub(crate) fn next_marks(s: &str) -> Option<usize> {
    s.match_indices('{').map(|(i, _)| i).find(|&i| !s[..i].ends_with('\\'))
}

/// The text of a subtitle file. Most are UTF-8, but Windows long wrote its own
/// encodings, and nothing in the file says which.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|&b| unit(b)).collect();
        String::from_utf16_lossy(&units)
    };
    // Without a mark: most other bytes of the numbers and arrows are zero.
    let zeros = |odd: usize| {
        let mut other = bytes.iter().take(200).skip(odd).step_by(2);
        let of = other.len();
        other.by_ref().filter(|b| **b == 0).count() * 2 > of
    };
    match bytes {
        [0xff, 0xfe, ..] => return utf16(u16::from_le_bytes),
        [0xfe, 0xff, ..] => return utf16(u16::from_be_bytes),
        _ if zeros(1) => return utf16(u16::from_le_bytes),
        _ if zeros(0) => return utf16(u16::from_be_bytes),
        _ => {}
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.into();
    }
    // Words of a Cyrillic text are made of upper bytes only; in Western
    // languages the odd accent stands between plain letters.
    let upper = bytes.iter().filter(|b| **b >= 0xc0).count();
    let within = bytes.windows(2).filter(|w| w[0] >= 0xc0 && w[1] >= 0xc0).count();
    let cyrillic = within * 2 > upper;
    let char_of = |b: u8| match b {
        0..0x80 => b as char,
        0xc0.. if cyrillic => char::from_u32(0x410 + b as u32 - 0xc0).unwrap_or('?'),
        0x80.. if cyrillic => CP1251[b as usize - 0x80],
        0x80..0xa0 => CP1252[b as usize - 0x80],
        _ => b as char,
    };
    bytes.iter().map(|&b| char_of(b)).collect()
}

/// Windows-1251 from 0x80 to 0xBF; the letters after that are in order.
#[rustfmt::skip]
const CP1251: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ',
    'ђ', '‘', '’', '“', '”', '•', '–', '—', '?', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ',
    ' ', 'Ў', 'ў', 'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '-', '®', 'Ї',
    '°', '±', 'І', 'і', 'ґ', 'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

/// Windows-1252 from 0x80 to 0x9F; the rest is as in Unicode.
#[rustfmt::skip]
const CP1252: [char; 32] = [
    '€', '?', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '?', 'Ž', '?',
    '?', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '?', 'ž', 'Ÿ',
];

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
    let text = text.trim_end_matches('\0');
    let duration = if p.duration > 0 { p.duration } else { DEFAULT_CUE };
    let end = p.pts.saturating_add(duration);
    if codec != Codec::Ass {
        return Cue::plain(p.pts, end, text);
    }
    // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text
    let f: Vec<&str> = text.splitn(9, ',').collect();
    let &[order, layer, style, _, l, r, v, _, text] = f.as_slice() else {
        return None;
    };
    let margins = [l, r, v].map(number);
    let ass = Ass {
        order: number(order) as u32,
        layer: number(layer) as i32,
        style: style.into(),
        margins,
    };
    says(text).then(|| Cue::new(p.pts, end, text.trim_end().into(), Some(ass)))
}

/// Whether there is anything to be seen.
fn says(ass: &str) -> bool {
    !ass_words(ass).trim().is_empty() || ass.contains("\\p")
}

/// The endings of files with subtitles. Those of DVDs are two, of which either
/// will do: `.idx` and `.sub`.
pub const KINDS: [&str; 7] = ["srt", "vtt", "ass", "ssa", "idx", "sub", "sup"];

/// Pictures are large. Those further away than this are read again before they
/// are needed.
const NEAR: Micros = 120_000_000;

/// The ending of a name, in small letters.
fn kind(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

pub fn is_subtitle(p: &Path) -> bool {
    KINDS.contains(&kind(p).as_str())
}

impl Subtitles {
    /// A track inside a video, whose cues come one after the other. Those of
    /// SubStation have a `header`.
    pub fn named(name: String, header: Option<&[u8]>) -> Self {
        let script = header
            .map(|h| Script::parse(&String::from_utf8_lossy(h)))
            .unwrap_or_default();
        Self {
            name,
            script,
            ..Self::default()
        }
    }

    /// A track inside a video that is made of pictures.
    pub fn pictures(name: String) -> Self {
        Self { name, pictures: true, ..Self::default() }
    }

    fn sorted(mut cues: Vec<Cue>, script: Script) -> Self {
        cues.sort_by_key(|c| c.start);
        let mut s = Self {
            cues,
            script,
            ..Self::default()
        };
        s.count_from(0);
        s
    }

    /// Works out `until` again from the cue at `i` on.
    fn count_from(&mut self, i: usize) {
        self.until.truncate(i);
        let mut last = self.until.last().copied().unwrap_or(Micros::MIN);
        for c in &self.cues[i..] {
            last = last.max(c.end);
            self.until.push(last);
        }
    }

    /// Adds a cue read from the video. Cues come again after a seek back;
    /// ones already known are ignored.
    pub fn add(&mut self, cue: Cue) {
        if self.pictures {
            return self.add_picture(cue);
        }
        let i = self.cues.partition_point(|c| c.start < cue.start);
        if !self.cues[i..]
            .iter()
            .take_while(|c| c.start == cue.start)
            .any(|c| c.line == cue.line)
        {
            self.cues.insert(i, cue);
            self.count_from(i);
        }
    }

    fn add_picture(&mut self, cue: Cue) {
        let (start, end) = (cue.start, cue.end);
        let i = self.cues.partition_point(|c| c.start < start);
        for c in &mut self.cues[..i] {
            c.end = c.end.min(start);
        }
        let mut same = self.cues[i..].iter_mut().take_while(|c| c.start == start);
        match same.find(|c| c.line == cue.line) {
            // Its end may be known better now.
            Some(c) => c.end = end,
            None => {
                let after = self.cues.partition_point(|c| c.start <= start);
                self.cues.insert(after, cue);
            }
        }
        let next = self.cues.partition_point(|c| c.start <= start);
        if let Some(until) = self.cues.get(next).map(|c| c.start) {
            self.cues[i..next].iter_mut().for_each(|c| c.end = c.end.min(until));
        }
        self.cues.retain(|c| (c.start - start).abs() < NEAR);
        self.count_from(0);
    }

    pub fn parse(text: &str) -> Self {
        let text = text
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if text.lines().any(|l| l.trim() == "[Events]") {
            return Self::parse_ass(&text);
        }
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
            let Some((a, b)) = timing.split_once("-->") else {
                continue;
            };
            // VTT may put settings after the end time.
            let b = b.split_whitespace().next().unwrap_or("");
            let (Some(start), Some(end)) = (time(a), time(b)) else {
                continue;
            };
            let text: Vec<&str> = lines.collect();
            if end > start {
                cues.extend(Cue::plain(start, end, &text.join("\n")));
            }
        }
        Self::sorted(cues, Script::default())
    }

    /// A SubStation file: a line for every cue, after one that says in which
    /// order its fields are.
    fn parse_ass(text: &str) -> Self {
        let mut cues = Vec::new();
        const USUAL: &str = "Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text";
        let mut names: Vec<&str> = USUAL.split(", ").collect();
        for (_, key, value) in entries(text).filter(|e| e.0 == "Events") {
            if key == "Format" && value.contains("Start") && value.contains("End") {
                names = value.split(',').map(str::trim).collect();
            }
            if key != "Dialogue" {
                continue;
            }
            // The text comes last and may have commas itself.
            let fields: Vec<&str> = value.splitn(names.len(), ',').collect();
            let get = |name| {
                names
                    .iter()
                    .position(|n| *n == name)
                    .and_then(|i| fields.get(i))
                    .copied()
                    .unwrap_or_default()
            };
            let (Some(start), Some(end)) = (time(get("Start")), time(get("End"))) else {
                continue;
            };
            let Some(text) = fields
                .last()
                .filter(|_| fields.len() == names.len())
                .filter(|t| says(t))
            else {
                continue;
            };
            if end > start {
                let margins = ["MarginL", "MarginR", "MarginV"].map(|n| number(get(n)));
                let (order, layer) = (cues.len() as u32, number(get("Layer")) as i32);
                let ass = Ass {
                    order,
                    layer,
                    style: get("Style").into(),
                    margins,
                };
                cues.push(Cue::new(start, end, text.trim_end().into(), Some(ass)));
            }
        }
        Self::sorted(cues, Script::parse(text))
    }

    /// The tracks of a file: one, except for pictures of a DVD. None if there
    /// is nothing in it.
    pub fn load(path: &Path) -> Vec<Self> {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let of = |file, name| Self { file: Some(file), ..Self::pictures(name) };
        let kind = kind(path);
        if kind == "sup" {
            return Pictures::of_blu_ray(path).map(|p| of(p, name(path))).into_iter().collect();
        }
        let list = match kind.as_str() {
            "sub" => ["idx", "IDX", "Idx"].iter().map(|e| path.with_extension(e)).find(|p| p.is_file()),
            _ => None,
        };
        let path = list.as_deref().unwrap_or(path);
        // Text of the longest film is far smaller; this is something else.
        if std::fs::metadata(path).map_or(true, |m| m.len() > 64 << 20) {
            return Vec::new();
        }
        let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
        let text = decode(&bytes);
        if list.is_some() || kind == "idx" {
            let tracks = Pictures::of_dvd(&text, path).into_iter();
            let called = |language: Option<String>| match language {
                Some(l) => format!("{} ({l})", name(path)),
                None => name(path),
            };
            return tracks.map(|(language, p)| of(p, called(language))).collect();
        }
        let s = Self { name: name(path), ..Self::parse(&text) };
        if s.cues.is_empty() { Vec::new() } else { vec![s] }
    }

    /// Has what is needed for `t` read, if it comes from a file of its own.
    pub fn come_to(&mut self, t: Micros) {
        let cues = self.file.as_mut().map(|f| f.come_to(t, NEAR)).unwrap_or_default();
        cues.into_iter().for_each(|c| self.add_picture(c));
    }

    /// Subtitle files next to `video` or in a folder for them: same stem,
    /// optionally with a language tag (`film.uz.srt`). Exact-stem matches come
    /// first.
    pub fn find_for(video: &Path) -> Vec<PathBuf> {
        let (Some(dir), Some(stem)) = (video.parent(), video.file_stem()) else {
            return Vec::new();
        };
        let stem = stem.to_string_lossy();
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        let list = |dir: &Path| {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().map(|e| e.path()))
        };
        let named = |p: &Path, names: &[&str]| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| names.iter().any(|m| m.eq_ignore_ascii_case(n)))
        };
        let mut found: Vec<PathBuf> = list(dir)
            .flat_map(|p| {
                if named(&p, &["subs", "subtitles", "sub"]) {
                    list(&p).collect()
                } else {
                    vec![p]
                }
            })
            .filter(|p| {
                let name = p
                    .file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                // "ep1" must not pick up "ep10.srt".
                let rest = name.strip_prefix(stem.as_ref());
                // The other half of an `.idx` is found by that.
                is_subtitle(p) && kind(p) != "sub" && rest.is_some_and(|r| !r.starts_with(|c: char| c.is_alphanumeric()))
            })
            .collect();
        found.sort_by_cached_key(|p| (p.as_os_str().len(), p.clone()));
        found
    }

    /// The cues to be seen at `t`, the lowest first.
    pub fn at(&self, t: Micros) -> Vec<&Cue> {
        let i = self.cues.partition_point(|c| c.start <= t);
        // Back to where all before are over.
        let from = self.until[..i].iter().rposition(|u| *u <= t).map_or(0, |i| i + 1);
        let mut shown: Vec<&Cue> = self.cues[from..i].iter().filter(|c| t < c.end).collect();
        shown.sort_by_key(|c| c.order());
        // The same words again would only be in the way.
        for i in (1..shown.len()).rev() {
            if shown[i].line.ass.is_none() && shown[..i].iter().any(|c| c.line == shown[i].line) {
                shown.remove(i);
            }
        }
        shown
    }

    /// The first cue after `t`.
    pub(crate) fn next(&self, t: Micros) -> Option<&Cue> {
        self.cues.get(self.cues.partition_point(|c| c.start <= t))
    }

    /// Whether anything is to be seen at `t`.
    pub fn any(&self, t: Micros) -> bool {
        let i = self.cues.partition_point(|c| c.start <= t);
        i > 0 && self.until[i - 1] > t
    }

    /// Has the fonts looked for that will be needed.
    pub fn prepare(&self, fonts: &Fonts) {
        // Styles say which they want.
        if !self.script.styles.is_empty() {
            fonts.prepare();
        } else {
            self.cues.iter().take(100).for_each(|c| c.prepare(fonts));
        }
    }

    /// What is said at `t`, without looks.
    pub fn words(&self, t: Micros) -> Option<String> {
        let words: Vec<String> = self.at(t).iter().map(|c| c.words()).filter(|w| !w.is_empty()).collect();
        (!words.is_empty()).then(|| words.join("\n"))
    }

    pub fn count(&self) -> usize {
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
        assert_eq!(s.count(), 2);
        assert_eq!(s.words(1_500_000).as_deref(), Some("Salom, dunyo!"));
        assert_eq!(s.words(2_600_000).as_deref(), None);
        assert_eq!(s.words(3_000_000).as_deref(), Some("Ikkinchi\nqator"));
        assert_eq!(s.words(0).as_deref(), None);
    }

    fn packet(data: &[u8]) -> Packet {
        Packet {
            stream: 2,
            pts: 1_000_000,
            dts: 0,
            duration: 2_000_000,
            keyframe: true,
            data: data.to_vec(),
        }
    }

    #[test]
    fn reads_cues_from_packets() {
        let ass = cue_from_packet(Codec::Ass, &packet(b"3,0,Default,,0,0,0,,{\\i1}Salom, dunyo\\Nikki")).unwrap();
        assert_eq!(ass.words(), "Salom, dunyo\nikki");
        assert_eq!((ass.start, ass.end), (1_000_000, 3_000_000));
        let mov = cue_from_packet(Codec::MovText, &packet(b"\x00\x05Salom\x00\x00\x00\x0cstyl")).unwrap();
        assert_eq!(mov.words(), "Salom");
        // Empty (MP4 marks gaps this way) and cut-off packets.
        for (codec, bad) in [
            (Codec::MovText, &b"\x00\x00"[..]),
            (Codec::MovText, b"\x00\x09Sa"),
            (Codec::Ass, b"3,0,Default"),
        ] {
            assert!(cue_from_packet(codec, &packet(bad)).is_none());
        }
    }

    #[test]
    fn cues_seen_again_after_a_seek_are_not_doubled() {
        let mut s = Subtitles::named("t".into(), None);
        let cue = |start, text: &str| Cue::plain(start, start + 10, text).unwrap();
        for c in [cue(50, "b"), cue(10, "a"), cue(50, "b"), cue(50, "c"), cue(10, "a")] {
            s.add(c);
        }
        assert_eq!(s.cues.iter().map(Cue::words).collect::<Vec<_>>(), ["a", "c", "b"]);
    }

    #[test]
    fn finds_files_of_this_video_only() {
        let dir = std::env::temp_dir().join(format!("velo-subs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        for n in [
            "ep1.mp4",
            "Subs/ep1.ru.ass",
            "Subs/ep2.srt",
            "ep1.uz.srt",
            "ep1.srt",
            "ep10.srt",
            "ep1.txt",
            "ep1_en.VTT",
        ] {
            std::fs::write(dir.join(n), "").unwrap();
        }
        let names: Vec<_> = Subtitles::find_for(&dir.join("ep1.mp4"))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["ep1.srt", "ep1.uz.srt", "ep1_en.VTT", "ep1.ru.ass"]);
    }

    #[test]
    fn words_that_look_like_markup_stay() {
        for (line, want) in [
            ("I <3 you", "I <3 you"),
            ("a < b and c > d", "a < b and c > d"),
            ("{not markup", "{not markup"),
            ("x {1, 2} y", "x {1, 2} y"),
            ("<i>so</i> <font color=\"red\">what</font>", "so what"),
            ("{\\an8}up {y:i}there", "up there"),
            ("<v Anna>Hi <00:01.500><c.loud>you</c>", "Hi you"),
            ("&amp;lt; &lt;b&gt;", "&lt; <b>"),
            ("ў < х", "ў < х"),
        ] {
            assert_eq!(Cue::plain(0, 1, line).unwrap().words(), want);
        }
    }

    #[test]
    fn absurd_times_are_refused() {
        for t in [
            "99999999999999999999:00:00",
            "4294967295:00:00,000",
            "1",
            "1:2:3:4",
            "::",
            "-1:00:00",
        ] {
            assert_eq!(time(t), None, "{t}");
        }
        assert_eq!(time("1:02:03.45"), Some(3_723_450_000));
    }

    #[test]
    fn cues_that_overlap_are_shown_together() {
        let s = Subtitles::parse(
            "00:01.000 --> 00:09.000\nSign\n\n00:02.000 --> 00:03.000\nWords\n\n00:02.000 --> 00:03.000\nWords\n",
        );
        assert_eq!(s.words(2_500_000).as_deref(), Some("Sign\nWords"));
        assert_eq!(s.words(3_500_000).as_deref(), Some("Sign"));
    }

    #[test]
    fn old_encodings_are_recognised() {
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n";
        // "Привет, ёлка" in Windows-1251, "Ça va, garçon – déjà" in 1252.
        let mut russian = srt.as_bytes().to_vec();
        russian.extend([0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2, b',', b' ', 0xb8, 0xeb, 0xea, 0xe0]);
        assert_eq!(
            Subtitles::parse(&decode(&russian)).words(1_500_000).as_deref(),
            Some("Привет, ёлка")
        );
        let mut french = srt.as_bytes().to_vec();
        french.extend(b"\xc7a va, gar\xe7on \x96 d\xe9j\xe0");
        assert_eq!(
            Subtitles::parse(&decode(&french)).words(1_500_000).as_deref(),
            Some("Ça va, garçon – déjà")
        );

        let text = format!("{srt}O‘zbekcha сўз\n");
        for marked in [true, false] {
            let units = || marked.then_some(0xfeff).into_iter().chain(text.encode_utf16());
            let little: Vec<u8> = units().flat_map(u16::to_le_bytes).collect();
            let big: Vec<u8> = units().flat_map(u16::to_be_bytes).collect();
            for bytes in [little, big] {
                assert_eq!(
                    Subtitles::parse(&decode(&bytes)).words(1_500_000).as_deref(),
                    Some("O‘zbekcha сўз"),
                    "{marked}"
                );
            }
        }
        assert_eq!(decode("oddiy matn".as_bytes()), "oddiy matn");
    }

    #[test]
    fn parses_ass() {
        let s = Subtitles::parse(
            "[Script Info]\nTitle: x\n\n[V4+ Styles]\nFormat: Name, Fontname\nStyle: Default,Arial\n\n[Events]\n\
             Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Comment: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,hidden\n\
             Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,{\\i1}Salom, dunyo{\\i0}\\Nikkinchi <3\n\
             Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,{\\pos(1,2)\\p1}m 0 0 l 100 0{\\p0}Shakl\n\
             Dialogue: 0,0:00:05.00,0:00:06.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 0\n",
        );
        // The last has shapes only, which are seen but not said.
        assert_eq!((s.count(), s.words(5_500_000)), (3, None));
        assert_eq!(s.words(1_500_000).as_deref(), Some("Salom, dunyo\nikkinchi <3"));
        assert_eq!(s.words(3_500_000).as_deref(), Some("Shakl"));
    }

    #[test]
    fn looks_are_kept() {
        for (line, want) in [
            ("<i>Salom</i>, dunyo", "{\\i1}Salom{\\i}, dunyo"),
            (
                "<font color=\"#ff8000\">a</font> <font color=red size=3>b</font>",
                "{\\c&H0080FF&}a{\\c} {\\c&H0000FF&}b{\\c}",
            ),
            ("<c.yellow.bg_blue>x</c><v Anna>y", "{\\c&H00FFFF&}x{\\c}y"),
            ("{\\an8\\pos(1,2)\\fs90}up {y:i}there", "{\\an8}up {\\i1}there"),
            ("<b>\nx\n</b>\n{1}", "{\\b1}x{\\b}\\N\\{1\\}"),
            ("C:\\New", "C:\\\u{2060}New"),
        ] {
            assert_eq!(&*Cue::plain(0, 1, line).unwrap().line.text, want);
        }
        assert!(Cue::plain(0, 1, "<i> </i>\n").is_none());
    }

    #[test]
    fn a_long_cue_is_found_behind_many_short_ones() {
        let cue = |start, end, text: &str| Cue::plain(start, end, text).unwrap();
        let mut s = Subtitles::named("t".into(), None);
        s.add(cue(0, 100_000, "long"));
        for i in (0..1000).rev() {
            s.add(cue(i * 10 + 5, i * 10 + 10, "short"));
        }
        let words = |t| s.at(t).iter().map(|c| c.words()).collect::<Vec<_>>();
        assert_eq!(
            (words(9997), words(9992), words(100_000)),
            (vec!["long".to_string(), "short".into()], vec!["long".into()], vec![])
        );
    }

    #[test]
    fn parses_vtt() {
        let s = Subtitles::parse("WEBVTT\n\n00:01.200 --> 00:02.000 align:start\nHello &amp; bye\n");
        assert_eq!(s.words(1_500_000).as_deref(), Some("Hello & bye"));
    }
}
