//! Text subtitles: SubRip (.srt), WebVTT (.vtt) and SubStation (.ass, .ssa)
//! files next to the video, and the text tracks inside Matroska and MP4 files.

use std::borrow::Cow;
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
    (2..=3).contains(&parts).then_some(secs as i64 * 1_000_000 + frac * 1000)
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
            first == '/' || first.is_alphabetic() || inside.chars().all(|c| c.is_ascii_digit() || matches!(c, ':' | '.'))
        }
        _ => first == '\\' || (first.is_ascii_alphabetic() && c.next() == Some(':')),
    };
    is.then_some(inside.len() + 2)
}

/// Drops markup and keeps the words.
fn clean(line: &str) -> String {
    const NAMED: [(&str, &str); 6] =
        [("&amp;", "&"), ("&lt;", "<"), ("&gt;", ">"), ("&nbsp;", " "), ("&lrm;", ""), ("&rlm;", "")];
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        if let Some(n) = markup(rest) {
            rest = &rest[n..];
        } else if let Some((name, text)) = NAMED.iter().find(|(name, _)| rest.starts_with(name)) {
            out.push_str(text);
            rest = &rest[name.len()..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out.trim().to_string()
}

/// The words of a SubStation line, without styling, comments and drawings.
fn ass_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut drawing = false;
    let mut rest = text;
    while let Some(at) = rest.find('{') {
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
    out.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ")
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
    let text = match codec {
        // ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text
        Codec::Ass => tidy(ass_words(text.splitn(9, ',').nth(8)?).lines().map(|l| l.trim().into())),
        _ => tidy(text.lines().map(clean)),
    }?;
    let duration = if p.duration > 0 { p.duration } else { DEFAULT_CUE };
    Some(Cue { start: p.pts, end: p.pts.saturating_add(duration), text })
}

/// The lines that say something; `None` if there are none.
fn tidy(lines: impl Iterator<Item = String>) -> Option<String> {
    let lines: Vec<String> = lines.filter(|l| !l.is_empty()).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

pub fn is_subtitle(p: &Path) -> bool {
    let kinds = ["srt", "vtt", "ass", "ssa"];
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| kinds.contains(&e.to_ascii_lowercase().as_str()))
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
            let Some((a, b)) = timing.split_once("-->") else { continue };
            // VTT may put settings after the end time.
            let b = b.split_whitespace().next().unwrap_or("");
            let (Some(start), Some(end)) = (time(a), time(b)) else { continue };
            if let Some(text) = tidy(lines.map(clean))
                && end > start
            {
                cues.push(Cue { start, end, text });
            }
        }
        cues.sort_by_key(|c| c.start);
        Self { cues, name: String::new() }
    }

    /// A SubStation file: a line for every cue, after one that says in which
    /// order its fields are.
    fn parse_ass(text: &str) -> Self {
        let mut cues = Vec::new();
        let mut order = (10, 1, 2);
        for line in text.lines().skip_while(|l| l.trim() != "[Events]").skip(1).take_while(|l| !l.starts_with('[')) {
            if let Some(names) = line.strip_prefix("Format:") {
                let at = |name| names.split(',').position(|n| n.trim() == name);
                if let (Some(start), Some(end)) = (at("Start"), at("End")) {
                    order = (names.split(',').count(), start, end);
                }
            } else if let Some(values) = line.strip_prefix("Dialogue:") {
                // The text comes last and may have commas itself.
                let fields: Vec<&str> = values.splitn(order.0, ',').collect();
                let at = |i: usize| fields.get(i).and_then(|f| time(f));
                if let (Some(start), Some(end)) = (at(order.1), at(order.2))
                    && fields.len() == order.0
                    && let Some(text) = tidy(ass_words(fields[order.0 - 1]).lines().map(|l| l.trim().into()))
                    && end > start
                {
                    cues.push(Cue { start, end, text });
                }
            }
        }
        cues.sort_by_key(|c| c.start);
        Self { cues, name: String::new() }
    }

    pub fn load(path: &Path) -> Option<Self> {
        // Subtitles of the longest film are far smaller; this is something else.
        if std::fs::metadata(path).ok()?.len() > 64 << 20 {
            return None;
        }
        let mut s = Self::parse(&decode(&std::fs::read(path).ok()?));
        if s.cues.is_empty() {
            return None;
        }
        s.name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Some(s)
    }

    /// Subtitle files next to `video` or in a folder for them: same stem,
    /// optionally with a language tag (`film.uz.srt`). Exact-stem matches come
    /// first.
    pub fn find_for(video: &Path) -> Vec<PathBuf> {
        let (Some(dir), Some(stem)) = (video.parent(), video.file_stem()) else { return Vec::new() };
        let stem = stem.to_string_lossy();
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let list = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().filter_map(|e| e.ok().map(|e| e.path()));
        let named = |p: &Path, names: &[&str]| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| names.iter().any(|m| m.eq_ignore_ascii_case(n)))
        };
        let mut found: Vec<PathBuf> = list(dir)
            .flat_map(|p| if named(&p, &["subs", "subtitles", "sub"]) { list(&p).collect() } else { vec![p] })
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

    /// Text shown at `t`, if any. Cues that overlap are shown together, the
    /// earlier one above.
    pub fn at(&self, t: Micros) -> Option<Cow<'_, str>> {
        // A sign may stand there while many people talk, but not for ever.
        const BACK: usize = 200;
        let i = self.cues.partition_point(|c| c.start <= t);
        let mut shown: Vec<&str> = Vec::new();
        for c in self.cues[i.saturating_sub(BACK)..i].iter().filter(|c| t < c.end) {
            // The same words again are a shadow or an outline.
            if !shown.contains(&c.text.as_str()) {
                shown.push(&c.text);
            }
        }
        match shown.as_slice() {
            [] => None,
            [one] => Some(Cow::Borrowed(one)),
            all => Some(all.join("\n").into()),
        }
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
        assert_eq!(s.at(1_500_000).as_deref(), Some("Salom, dunyo!"));
        assert_eq!(s.at(2_600_000).as_deref(), None);
        assert_eq!(s.at(3_000_000).as_deref(), Some("Ikkinchi\nqator"));
        assert_eq!(s.at(0).as_deref(), None);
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
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        for n in ["ep1.mp4", "Subs/ep1.ru.ass", "Subs/ep2.srt", "ep1.uz.srt", "ep1.srt", "ep10.srt", "ep1.txt", "ep1_en.VTT"] {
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
            assert_eq!(clean(line), want);
        }
    }

    #[test]
    fn absurd_times_are_refused() {
        for t in ["99999999999999999999:00:00", "4294967295:00:00,000", "1", "1:2:3:4", "::", "-1:00:00"] {
            assert_eq!(time(t), None, "{t}");
        }
        assert_eq!(time("1:02:03.45"), Some(3_723_450_000));
    }

    #[test]
    fn cues_that_overlap_are_shown_together() {
        let s = Subtitles::parse(
            "00:01.000 --> 00:09.000\nSign\n\n00:02.000 --> 00:03.000\nWords\n\n00:02.000 --> 00:03.000\nWords\n",
        );
        assert_eq!(s.at(2_500_000).as_deref(), Some("Sign\nWords"));
        assert_eq!(s.at(3_500_000).as_deref(), Some("Sign"));
    }

    #[test]
    fn old_encodings_are_recognised() {
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n";
        // "Привет, ёлка" in Windows-1251, "Ça va, garçon – déjà" in 1252.
        let mut russian = srt.as_bytes().to_vec();
        russian.extend([0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2, b',', b' ', 0xb8, 0xeb, 0xea, 0xe0]);
        assert_eq!(Subtitles::parse(&decode(&russian)).at(1_500_000).as_deref(), Some("Привет, ёлка"));
        let mut french = srt.as_bytes().to_vec();
        french.extend(b"\xc7a va, gar\xe7on \x96 d\xe9j\xe0");
        assert_eq!(Subtitles::parse(&decode(&french)).at(1_500_000).as_deref(), Some("Ça va, garçon – déjà"));

        let text = format!("{srt}O‘zbekcha сўз\n");
        for marked in [true, false] {
            let units = || marked.then_some(0xfeff).into_iter().chain(text.encode_utf16());
            let little: Vec<u8> = units().flat_map(u16::to_le_bytes).collect();
            let big: Vec<u8> = units().flat_map(u16::to_be_bytes).collect();
            for bytes in [little, big] {
                assert_eq!(Subtitles::parse(&decode(&bytes)).at(1_500_000).as_deref(), Some("O‘zbekcha сўз"), "{marked}");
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
        assert_eq!(s.len(), 2);
        assert_eq!(s.at(1_500_000).as_deref(), Some("Salom, dunyo\nikkinchi <3"));
        assert_eq!(s.at(3_500_000).as_deref(), Some("Shakl"));
    }

    #[test]
    fn parses_vtt() {
        let s = Subtitles::parse("WEBVTT\n\n00:01.200 --> 00:02.000 align:start\nHello &amp; bye\n");
        assert_eq!(s.at(1_500_000).as_deref(), Some("Hello & bye"));
    }
}
