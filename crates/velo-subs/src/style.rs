//! What SubStation (.ass, .ssa) says about looks: the styles at the start of a
//! file, and the marks within the text that change them.

use std::sync::Arc;

use crate::cue::next_marks;
use crate::fonts::Wanted;
use crate::shape::{Point, Shape, point};

/// Red, green, blue and how opaque, 0 to 1.
pub type Color = [f32; 4];

const WHITE: Color = [1.0; 4];
const BLACK: Color = [0.0, 0.0, 0.0, 1.0];

/// How letters look. Sizes are in the units of the script.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub font: Wanted,
    /// Height of a line.
    pub size: f32,
    /// Letters, letters not sung yet, outline, shadow.
    pub colors: [Color; 4],
    pub underline: bool,
    pub strike: bool,
    pub scale: (f32, f32),
    pub spacing: f32,
    /// Degrees around the axes that point right, down and at the viewer.
    pub turn: [f32; 3],
    pub shear: (f32, f32),
    pub border: (f32, f32),
    pub shadow: (f32, f32),
    /// Like a Gaussian of this width, and how often edges are softened.
    pub blur: f32,
    pub soften: f32,
    /// A box behind the text in place of an outline.
    pub boxed: bool,
    /// The text describes shapes, in units this many times smaller.
    pub shapes: Option<f32>,
    /// How far shapes are moved down.
    pub lower: f32,
    pub sung: Option<Sung>,
}

/// When a syllable is sung, in milliseconds from the start of the cue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sung {
    pub from: f32,
    pub to: f32,
    pub how: Sing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sing {
    /// All letters change at once,
    Whole,
    /// one after the other,
    Sweep,
    /// or they get their outline.
    Outline,
}

/// How a cue is laid out if it does not say so itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub name: String,
    pub look: Look,
    /// As on the number keys: 1 to 3 at the bottom, 7 to 9 at the top.
    pub align: u8,
    /// Left, right, and above or below.
    pub margins: [f32; 3],
}

impl Default for Style {
    fn default() -> Self {
        Self {
            name: "Default".into(),
            look: Look {
                font: Wanted {
                    family: "Arial".into(),
                    weight: 400,
                    italic: false,
                },
                size: 18.0,
                colors: [WHITE, [0.0, 1.0, 1.0, 1.0], BLACK, BLACK],
                underline: false,
                strike: false,
                scale: (1.0, 1.0),
                spacing: 0.0,
                turn: [0.0; 3],
                shear: (0.0, 0.0),
                border: (2.0, 2.0),
                shadow: (3.0, 3.0),
                blur: 0.0,
                soften: 0.0,
                boxed: false,
                shapes: None,
                lower: 0.0,
                sung: None,
            },
            align: 2,
            margins: [20.0, 20.0, 20.0],
        }
    }
}

/// The part of a script that all its cues share.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    /// The size of the screen that positions are given on.
    pub size: Option<(f32, f32)>,
    /// How lines are broken: 0 and 3 make them about as long as each other,
    /// 1 fills them, 2 leaves them as they are.
    pub wrap: u8,
    /// Outlines grow with the picture, as letters do.
    pub scaled_border: bool,
    pub styles: Vec<Style>,
}

/// The number at the start of `s`, or 0. Nothing on a screen is farther away
/// than this allows.
pub fn number(s: &str) -> f32 {
    let s = s.trim();
    let end = s
        .char_indices()
        .take_while(|&(i, c)| c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+')))
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    s[..end]
        .parse::<f32>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        .clamp(-1e5, 1e5)
}

/// `&HAABBGGRR&`, `&HBBGGRR&` or a decimal number, as bits.
fn bits(s: &str) -> u32 {
    let s = s.trim().trim_start_matches('&');
    match s.strip_prefix(['H', 'h']) {
        Some(hex) => hex.chars().map_while(|c| c.to_digit(16)).fold(0u32, |v, d| v << 4 | d),
        None => {
            let digits = s.trim_start_matches('-').chars().map_while(|c| c.to_digit(10));
            let v = digits.fold(0u32, |v, d| v.wrapping_mul(10).wrapping_add(d));
            if s.starts_with('-') { v.wrapping_neg() } else { v }
        }
    }
}

fn color(s: &str) -> Color {
    let v = bits(s);
    let part = |shift: u32| (v >> shift & 255) as f32 / 255.0;
    [part(0), part(8), part(16), 1.0 - part(24)]
}

/// The old numbers for places: 1 to 3 from left to right, 4 more at the top, 8
/// more in the middle.
fn old_align(n: u8) -> u8 {
    let side = n & 3;
    if side == 0 {
        return 2;
    }
    side + if n & 4 != 0 {
        6
    } else if n & 8 != 0 {
        3
    } else {
        0
    }
}

fn weight(n: f32) -> u16 {
    match n as i32 {
        0 => 400,
        1 | -1 => 700,
        n => n.clamp(100, 900) as u16,
    }
}

/// Lines of `[Section]`s: the section, what stands before the colon, and what
/// comes after it.
pub fn entries(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut section = "";
    text.lines().filter_map(move |l| {
        let l = l.trim_end().trim_start_matches('\u{feff}');
        if l.starts_with('[') && l.ends_with(']') {
            section = &l[1..l.len() - 1];
            return None;
        }
        let (key, value) = l.split_once(':')?;
        Some((section, key.trim(), value.trim_start()))
    })
}

impl Script {
    pub fn parse(text: &str) -> Script {
        let mut script = Script::default();
        let (mut width, mut height) = (0.0, 0.0);
        let mut order: Vec<String> = Vec::new();
        for (section, key, value) in entries(text) {
            let styles = section.to_ascii_lowercase().ends_with("styles");
            match key {
                "PlayResX" => width = number(value),
                "PlayResY" => height = number(value),
                "WrapStyle" => script.wrap = number(value) as u8,
                "ScaledBorderAndShadow" => script.scaled_border = is_yes(value),
                "Format" if styles => order = value.split(',').map(|n| n.trim().to_ascii_lowercase()).collect(),
                "Style" if styles => {
                    let old = !section.contains('+');
                    script.styles.push(style(value, &order, old));
                }
                _ => {}
            }
        }
        // One side is enough to know the other, with the shapes of old screens.
        script.size = match (width > 0.0, height > 0.0) {
            (true, true) => Some((width, height)),
            (true, false) => Some((
                width,
                if width == 1280.0 {
                    1024.0
                } else {
                    (width * 0.75).max(1.0)
                },
            )),
            (false, true) => Some((
                if height == 1024.0 {
                    1280.0
                } else {
                    (height * 4.0 / 3.0).max(1.0)
                },
                height,
            )),
            _ => None,
        };
        script
    }

    /// The style of this name, or the one for all that have none.
    pub fn style(&self, name: &str) -> Style {
        let name = name.trim().trim_start_matches('*');
        let find = |name: &str| self.styles.iter().rev().find(|s| s.name.eq_ignore_ascii_case(name));
        find(name)
            .or_else(|| find("Default"))
            .or(self.styles.first())
            .cloned()
            .unwrap_or_default()
    }
}

fn is_yes(s: &str) -> bool {
    s.trim().eq_ignore_ascii_case("yes") || number(s) != 0.0
}

fn style(line: &str, order: &[String], old: bool) -> Style {
    const USUAL: [&str; 23] = [
        "name",
        "fontname",
        "fontsize",
        "primarycolour",
        "secondarycolour",
        "outlinecolour",
        "backcolour",
        "bold",
        "italic",
        "underline",
        "strikeout",
        "scalex",
        "scaley",
        "spacing",
        "angle",
        "borderstyle",
        "outline",
        "shadow",
        "alignment",
        "marginl",
        "marginr",
        "marginv",
        "encoding",
    ];
    let mut s = Style::default();
    let l = &mut s.look;
    for (i, v) in line.split(',').enumerate() {
        let name = if order.is_empty() {
            USUAL.get(i).copied()
        } else {
            order.get(i).map(String::as_str)
        };
        let n = number(v);
        match name.unwrap_or_default() {
            "name" => s.name = v.trim().trim_start_matches('*').into(),
            "fontname" => l.font.family = v.trim().into(),
            "fontsize" => l.size = n.abs(),
            "primarycolour" => l.colors[0] = color(v),
            "secondarycolour" => l.colors[1] = color(v),
            "outlinecolour" | "tertiarycolour" => l.colors[2] = color(v),
            "backcolour" => l.colors[3] = color(v),
            "bold" => l.font.weight = weight(n),
            "italic" => l.font.italic = n != 0.0,
            "underline" => l.underline = n != 0.0,
            "strikeout" => l.strike = n != 0.0,
            "scalex" => l.scale.0 = n / 100.0,
            "scaley" => l.scale.1 = n / 100.0,
            "spacing" => l.spacing = n,
            "angle" => l.turn[2] = n,
            "borderstyle" => l.boxed = n == 3.0 || n == 4.0,
            "outline" => l.border = (n.max(0.0), n.max(0.0)),
            "shadow" => l.shadow = (n, n),
            "alignment" if old => s.align = old_align(n as u8),
            "alignment" => s.align = if (1.0..=9.0).contains(&n) { n as u8 } else { 2 },
            "marginl" => s.margins[0] = n,
            "marginr" => s.margins[1] = n,
            "marginv" => s.margins[2] = n,
            _ => {}
        }
    }
    if old {
        // Colours of the old kind have no opacity, and shadows the colour of
        // the outline's.
        l.colors.iter_mut().for_each(|c| c[3] = 1.0);
    }
    s
}

/// Letters or shapes that look the same.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub look: Look,
    pub text: String,
}

/// From one place to another, between two times.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Path {
    pub from: Point,
    pub to: Point,
    /// Milliseconds; all of the cue if both are zero.
    pub when: (f32, f32),
}

/// What part of the screen a cue may be seen in.
#[derive(Clone, Debug, PartialEq)]
pub enum Clip {
    Within([f32; 4]),
    Outside([f32; 4]),
    /// Shapes in units so many times smaller; `true` for outside them.
    Shape(String, f32, bool),
}

/// Opacity at four times: from the first of three until the first time, to the
/// second at the second, until the third, to the last at the fourth.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fade {
    pub alpha: [f32; 3],
    pub at: [f32; 4],
}

impl Fade {
    pub fn alpha(&self, t: f32) -> f32 {
        let [a, b, c] = self.alpha;
        let [t0, t1, t2, t3] = self.at;
        let part = |from: f32, to: f32| ((t - from) / (to - from).max(1e-3)).clamp(0.0, 1.0);
        if t < t1 {
            a + (b - a) * part(t0, t1)
        } else {
            b + (c - b) * part(t2, t3)
        }
    }
}

/// A cue with all its marks understood, as it is at one time.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub runs: Vec<Run>,
    pub align: u8,
    pub wrap: u8,
    pub path: Option<Path>,
    /// Around which it turns.
    pub center: Option<Point>,
    pub clip: Option<Clip>,
    pub fade: Option<Fade>,
    /// Between these times it looks different at every moment. If the ends are
    /// the same, it changes once.
    pub changes: Vec<(f32, f32)>,
}

/// Names of marks. The longer come first, as values follow without a space.
const NAMES: [&str; 48] = [
    "alpha", "iclip", "xbord", "ybord", "xshad", "yshad", "blur", "bord", "clip", "fade", "fscx", "fscy", "move",
    "shad", "fad", "fax", "fay", "frx", "fry", "frz", "fsc", "fsp", "org", "pbo", "pos", "1a", "1c", "2a", "2c", "3a",
    "3c", "4a", "4c", "an", "be", "fe", "fn", "fr", "fs", "kf", "ko", "kt", "a", "b", "c", "i", "k", "K",
];
/// Those of one letter that others begin with.
const SHORT: [&str; 6] = ["p", "q", "r", "s", "t", "u"];

struct Reader<'a> {
    script: &'a Script,
    base: Style,
    look: Look,
    event: Event,
    /// Milliseconds from the start of the cue, and how long it is on.
    t: f32,
    long: f32,
    placed: bool,
    /// When the next syllable begins.
    sings: f32,
}

/// Understands the text of a cue as it looks `t` milliseconds after its start.
pub fn read(text: &str, script: &Script, base: Style, t: f32, long: f32) -> Event {
    let event = Event {
        runs: Vec::new(),
        align: base.align,
        wrap: script.wrap,
        path: None,
        center: None,
        clip: None,
        fade: None,
        changes: Vec::new(),
    };
    let mut r = Reader {
        script,
        look: base.look.clone(),
        base,
        event,
        t,
        long,
        placed: false,
        sings: 0.0,
    };
    let mut rest = text;
    while let Some(at) = next_marks(rest) {
        let Some(end) = rest[at..].find('}') else { break };
        r.words(&rest[..at]);
        r.marks(&rest[at + 1..at + end], None);
        rest = &rest[at + end + 1..];
    }
    r.words(rest);
    r.event
}

impl Reader<'_> {
    fn words(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let text = if self.look.shapes.is_some() {
            text.to_string()
        } else {
            let mut out = String::with_capacity(text.len());
            let mut chars = text.chars().peekable();
            while let Some(c) = chars.next() {
                let next = chars.peek().copied();
                match (c, next) {
                    ('\\', Some('N')) => out.push('\n'),
                    ('\\', Some('n')) => out.push(if self.event.wrap == 2 { '\n' } else { ' ' }),
                    ('\\', Some('h')) => out.push('\u{a0}'),
                    ('\\', Some(c @ ('{' | '}'))) => out.push(c),
                    ('\r' | '\n', _) => continue,
                    ('\t', _) => {
                        out.push(' ');
                        continue;
                    }
                    _ => {
                        out.push(c);
                        continue;
                    }
                }
                chars.next();
            }
            out
        };
        match self.event.runs.last_mut() {
            Some(last) if last.look == self.look && self.look.shapes.is_none() => last.text.push_str(&text),
            _ => self.event.runs.push(Run {
                look: self.look.clone(),
                text,
            }),
        }
    }

    /// Follows the marks in `s`. With `part`, only so much of the way to what
    /// they say.
    fn marks(&mut self, s: &str, part: Option<f32>) {
        let mut rest = s;
        while let Some(at) = rest.find('\\') {
            rest = rest[at + 1..].trim_start();
            let Some(name) = NAMES.iter().chain(&SHORT).find(|n| rest.starts_with(**n)) else {
                continue;
            };
            rest = &rest[name.len()..];
            // Values in brackets may have marks in them.
            let value;
            if let Some(inside) = rest.trim_start().strip_prefix('(') {
                let mut deep = 1;
                let end = inside.char_indices().find(|&(_, c)| {
                    deep += (c == '(') as i32 - (c == ')') as i32;
                    deep == 0
                });
                let end = end.map_or(inside.len(), |(i, _)| i);
                value = &inside[..end];
                rest = &inside[(end + 1).min(inside.len())..];
            } else {
                let end = rest.find('\\').unwrap_or(rest.len());
                value = &rest[..end];
                rest = &rest[end..];
            }
            self.mark(name, value.trim(), part);
        }
    }

    fn mark(&mut self, name: &str, value: &str, part: Option<f32>) {
        let k = part.unwrap_or(1.0);
        let none = value.is_empty();
        let n = number(value);
        let go = |from: f32, to: f32| from + (to - from) * k;
        let base = &self.base.look;
        let l = &mut self.look;
        match name {
            "b" => l.font.weight = if none { base.font.weight } else { weight(n) },
            "i" => l.font.italic = if none { base.font.italic } else { n != 0.0 },
            "u" => l.underline = if none { base.underline } else { n != 0.0 },
            "s" => l.strike = if none { base.strike } else { n != 0.0 },
            "fn" => {
                l.font.family = if none || value == "0" {
                    base.font.family.clone()
                } else {
                    Arc::from(value)
                }
            }
            "fs" => {
                let to = match value.as_bytes().first() {
                    None => base.size,
                    Some(b'+' | b'-') => l.size * (1.0 + n / 10.0),
                    _ => n,
                };
                l.size = go(l.size, if to > 0.0 { to } else { base.size });
            }
            "fscx" => l.scale.0 = go(l.scale.0, if none { base.scale.0 } else { n.max(0.0) / 100.0 }),
            "fscy" => l.scale.1 = go(l.scale.1, if none { base.scale.1 } else { n.max(0.0) / 100.0 }),
            "fsc" => l.scale = base.scale,
            "fsp" => l.spacing = go(l.spacing, if none { base.spacing } else { n }),
            "frx" => l.turn[0] = go(l.turn[0], n),
            "fry" => l.turn[1] = go(l.turn[1], n),
            "frz" | "fr" => l.turn[2] = go(l.turn[2], if none { base.turn[2] } else { n }),
            "fax" => l.shear.0 = go(l.shear.0, n),
            "fay" => l.shear.1 = go(l.shear.1, n),
            "bord" | "xbord" | "ybord" => {
                let n = n.max(0.0);
                if name != "ybord" {
                    l.border.0 = go(l.border.0, if none { base.border.0 } else { n });
                }
                if name != "xbord" {
                    l.border.1 = go(l.border.1, if none { base.border.1 } else { n });
                }
            }
            "shad" | "xshad" | "yshad" => {
                if name != "yshad" {
                    l.shadow.0 = go(l.shadow.0, if none { base.shadow.0 } else { n });
                }
                if name != "xshad" {
                    l.shadow.1 = go(l.shadow.1, if none { base.shadow.1 } else { n });
                }
            }
            "blur" => l.blur = go(l.blur, n.clamp(0.0, 100.0)),
            "be" => l.soften = go(l.soften, n.clamp(0.0, 127.0)),
            "c" | "1c" | "2c" | "3c" | "4c" => {
                let i = if name == "c" {
                    0
                } else {
                    (name.as_bytes()[0] - b'1') as usize
                };
                let to = if none { base.colors[i] } else { color(value) };
                for c in 0..3 {
                    l.colors[i][c] = go(l.colors[i][c], to[c]);
                }
            }
            "alpha" | "1a" | "2a" | "3a" | "4a" => {
                let which = if name == "alpha" {
                    0..4
                } else {
                    (name.as_bytes()[0] - b'1') as usize..(name.as_bytes()[0] - b'0') as usize
                };
                for i in which {
                    let to = if none {
                        base.colors[i][3]
                    } else {
                        1.0 - (bits(value) & 255) as f32 / 255.0
                    };
                    l.colors[i][3] = go(l.colors[i][3], to);
                }
            }
            "r" => {
                let (shapes, sung) = (l.shapes, l.sung);
                *l = if none {
                    base.clone()
                } else {
                    self.script.style(value).look
                };
                (l.shapes, l.sung) = (shapes, sung);
            }
            "p" => l.shapes = (n >= 1.0).then(|| 2f32.powi((n as i32 - 1).min(16))),
            "pbo" => l.lower = n,
            "q" => self.event.wrap = if none { self.script.wrap } else { n as u8 },
            // Only the first of these counts.
            "an" | "a" if !self.placed => {
                self.placed = true;
                self.event.align = match (name, n as u8) {
                    ("an", n @ 1..=9) => n,
                    ("a", n @ 1..) => old_align(n),
                    _ => self.base.align,
                };
            }
            "k" | "K" | "kf" | "ko" | "kt" => {
                if name == "kt" {
                    self.sings = n * 10.0;
                    return;
                }
                let from = self.sings;
                self.sings += if none { 1000.0 } else { n * 10.0 };
                let how = match name {
                    "k" => Sing::Whole,
                    "ko" => Sing::Outline,
                    _ => Sing::Sweep,
                };
                self.event
                    .changes
                    .push((from, if how == Sing::Sweep { self.sings } else { from }));
                l.sung = Some(Sung {
                    from,
                    to: self.sings,
                    how,
                });
            }
            _ => self.placing(name, value),
        }
    }

    /// Marks with several values, most of them for the whole cue.
    fn placing(&mut self, name: &str, value: &str) {
        if name == "t" {
            return self.change(value);
        }
        let v: Vec<f32> = value.split(',').map(number).collect();
        let e = &mut self.event;
        match (name, v.as_slice()) {
            ("pos", &[x, y]) if e.path.is_none() => {
                e.path = Some(Path {
                    from: point(x, y),
                    to: point(x, y),
                    when: (0.0, 0.0),
                });
            }
            ("move", &[x0, y0, x1, y1, ..]) if e.path.is_none() => {
                let when = if let [.., a, b] = v[4..] {
                    (a.min(b), a.max(b))
                } else {
                    (0.0, 0.0)
                };
                let when = if when.1 <= 0.0 { (0.0, self.long) } else { when };
                e.path = Some(Path {
                    from: point(x0, y0),
                    to: point(x1, y1),
                    when,
                });
            }
            ("org", &[x, y]) if e.center.is_none() => e.center = Some(point(x, y)),
            ("fad" | "fade", &[into, out]) if e.fade.is_none() => {
                e.fade = Some(Fade {
                    alpha: [0.0, 1.0, 0.0],
                    at: [0.0, into, self.long - out, self.long],
                });
            }
            ("fad" | "fade", &[a, b, c, t0, t1, t2, t3]) if e.fade.is_none() => {
                let alpha = [a, b, c].map(|a| 1.0 - (a / 255.0).clamp(0.0, 1.0));
                e.fade = Some(Fade {
                    alpha,
                    at: [t0, t1, t2, t3],
                });
            }
            ("clip", &[x0, y0, x1, y1]) => e.clip = Some(Clip::Within([x0, y0, x1, y1])),
            ("iclip", &[x0, y0, x1, y1]) => e.clip = Some(Clip::Outside([x0, y0, x1, y1])),
            ("clip" | "iclip", _) if value.contains(['m', 'M']) => {
                let (scale, shape) = match value.split_once(',') {
                    Some((n, shape)) => (2f32.powi((number(n) as i32 - 1).clamp(0, 16)), shape),
                    None => (1.0, value),
                };
                e.clip = Some(Clip::Shape(shape.into(), scale, name == "iclip"));
            }
            _ => {}
        }
    }

    /// `\t(from,to,speed,marks)`, all but the last of which may be missing.
    fn change(&mut self, value: &str) {
        let at = value.find('\\').unwrap_or(value.len());
        let v: Vec<f32> = value[..at]
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(number)
            .collect();
        let (from, to, speed) = match *v.as_slice() {
            [] => (0.0, self.long, 1.0),
            [speed] => (0.0, self.long, speed),
            [from, to] => (from, to, 1.0),
            [from, to, speed, ..] => (from, to, speed),
        };
        let to = if to <= from && v.len() < 2 { self.long } else { to };
        let part = if self.t < from {
            0.0
        } else if self.t >= to {
            1.0
        } else {
            ((self.t - from) / (to - from)).powf(speed.clamp(0.0, 100.0))
        };
        self.event.changes.push((from, to.max(from)));
        if part > 0.0 {
            self.marks(&value[at..], Some(part));
        }
    }
}

/// Reads shapes such as `m 0 0 l 100 0 100 50 b 1 2 3 4 5 6`. `at` says where
/// a point of theirs is.
pub fn shapes(text: &str, at: impl Fn(f32, f32) -> Point) -> Shape {
    let mut shape = Shape::default();
    let mut how = 'm';
    let mut x = None;
    let mut pen = Point::default();
    // Points of a curve that is not complete yet, or of a spline.
    let mut points: Vec<Point> = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        let Some(c) = rest.chars().next() else { break };
        if c.is_ascii_alphabetic() {
            // A spline goes on with `p`, and `c` closes it.
            if how == 's' && c != 'p' {
                if c == 'c' {
                    points.extend_from_within(..points.len().min(3));
                }
                spline(&mut shape, &points);
            }
            if c != 'p' {
                points.clear();
                if c == 's' {
                    points.push(pen);
                }
                how = c.to_ascii_lowercase();
            }
            x = None;
            rest = &rest[1..];
            continue;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let n = number(&rest[..end]);
        rest = &rest[end..];
        let Some(x) = x.take() else {
            x = Some(n);
            continue;
        };
        pen = at(x, n);
        match how {
            'm' | 'n' => shape.move_to(pen),
            'l' => shape.line_to(pen),
            'b' => {
                points.push(pen);
                if let [b, c, d] = *points.as_slice() {
                    shape.curve_to(b, c, d);
                    points.clear();
                }
            }
            's' => points.push(pen),
            _ => {}
        }
    }
    if how == 's' {
        spline(&mut shape, &points);
    }
    shape.close();
    shape
}

/// A curve that `points` pull towards themselves.
fn spline(shape: &mut Shape, points: &[Point]) {
    for (i, p) in points.windows(4).enumerate() {
        let on = |a: Point, b: Point, c: Point| (a + b * 4.0 + c) * (1.0 / 6.0);
        if i == 0 {
            shape.line_to(on(p[0], p[1], p[2]));
        }
        let (b, c) = ((p[1] * 2.0 + p[2]) * (1.0 / 3.0), (p[1] + p[2] * 2.0) * (1.0 / 3.0));
        shape.curve_to(b, c, on(p[1], p[2], p[3]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, t: f32) -> Event {
        read(text, &Script::default(), Style::default(), t, 5000.0)
    }

    fn words(e: &Event) -> Vec<&str> {
        e.runs.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn styles_are_read_in_the_order_the_file_says() {
        let s = Script::parse(
            "[Script Info]\nPlayResX: 1280\nPlayResY: 720\nScaledBorderAndShadow: yes\nWrapStyle: 2\n\n[V4+ Styles]\n\
             Format: Name, Fontsize, Fontname, PrimaryColour, Bold, Alignment, Outline, MarginV, BorderStyle\n\
             Style: Default,40,Noto Sans,&H000000FF,-1,8,1.5,30,1\nStyle: Sign,20,Arial,&H80FFFFFF,0,2,0,0,3\n",
        );
        assert_eq!((s.size, s.wrap, s.scaled_border), (Some((1280.0, 720.0)), 2, true));
        let d = s.style("default");
        assert_eq!(
            (d.look.size, d.look.font.weight, d.align, d.margins[2]),
            (40.0, 700, 8, 30.0)
        );
        assert_eq!((d.look.colors[0], d.look.border), ([1.0, 0.0, 0.0, 1.0], (1.5, 1.5)));
        let sign = s.style("*Sign");
        assert!(sign.look.boxed && (sign.look.colors[0][3] - 0.498).abs() < 0.01);
        assert_eq!(s.style("nobody").name, "Default");
    }

    #[test]
    fn styles_of_the_old_kind() {
        let s = Script::parse(
            "[V4 Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, TertiaryColour, BackColour, Bold, \
             Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, AlphaLevel, Encoding\n\
             Style: Default,Arial,24,16777215,65535,255,0,0,0,1,2,1,6,10,10,12,0,1\n",
        );
        let d = s.style("Default");
        assert_eq!(
            (d.align, d.look.colors[0], d.look.colors[2]),
            (8, WHITE, [1.0, 0.0, 0.0, 1.0])
        );
    }

    #[test]
    fn marks_change_what_comes_after_them() {
        let e = at(
            "a{\\i1\\b1\\c&H0000FF&}b{\\fs40\\fnNoto Sans\\bord0}c{\\r}d\\Ne\\h{comment}f",
            0.0,
        );
        assert_eq!(words(&e), ["a", "b", "c", "d\ne\u{a0}f"]);
        let l = |i: usize| &e.runs[i].look;
        assert!(l(1).font.italic && l(1).font.weight == 700 && l(1).colors[0] == [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(
            (l(2).size, &*l(2).font.family, l(2).border),
            (40.0, "Noto Sans", (0.0, 0.0))
        );
        assert_eq!(l(3), l(0));
        // Half a mark, a bracket too few, and numbers that are none.
        for bad in [
            "{\\",
            "{\\pos(1",
            "{\\t(\\t(\\t(}x",
            "{\\fs1e99999\\fscxnan\\move(1,2,3)\\clip(m)}x",
            "{\\k-99999999}x",
        ] {
            at(bad, 10.0);
        }
    }

    #[test]
    fn places_and_the_way_there() {
        let e = at(
            "{\\an7\\an3\\move(0,0,100,50,1000,3000)\\pos(9,9)\\org(5,6)\\fad(500,1000)\\clip(1,2,3,4)}x",
            0.0,
        );
        assert_eq!(e.align, 7);
        assert_eq!(
            e.path,
            Some(Path {
                from: point(0.0, 0.0),
                to: point(100.0, 50.0),
                when: (1000.0, 3000.0)
            })
        );
        assert_eq!(
            (e.center, e.clip),
            (Some(point(5.0, 6.0)), Some(Clip::Within([1.0, 2.0, 3.0, 4.0])))
        );
        let f = e.fade.unwrap();
        for (t, want) in [
            (0.0, 0.0),
            (250.0, 0.5),
            (500.0, 1.0),
            (3999.0, 1.0),
            (4500.0, 0.5),
            (5000.0, 0.0),
        ] {
            assert!((f.alpha(t) - want).abs() < 0.01, "{t}");
        }
        let f = at("{\\fade(255,0,128,0,100,200,300)}x", 0.0).fade.unwrap();
        assert!((f.alpha(-5.0), f.alpha(150.0)) == (0.0, 1.0) && (f.alpha(900.0) - 0.498).abs() < 0.01);
        assert_eq!(at("{\\a6}x", 0.0).align, 8);
        assert_eq!(at("{\\a11}x", 0.0).align, 6);
    }

    #[test]
    fn looks_change_with_time() {
        let text = "{\\t(1000,2000,\\fscx200\\1c&HFF0000&\\clip(1,1,2,2))}x{\\t(\\frz360)}y";
        let scale = |t| at(text, t).runs[0].look.scale.0;
        assert_eq!(
            (scale(0.0), scale(1000.0), scale(1500.0), scale(9000.0)),
            (1.0, 1.0, 1.5, 2.0)
        );
        let e = at(text, 2500.0);
        assert_eq!(e.changes, [(1000.0, 2000.0), (0.0, 5000.0)]);
        assert_eq!(
            (e.runs[0].look.colors[0], e.runs[1].look.turn[2]),
            ([0.0, 0.0, 1.0, 1.0], 180.0)
        );
    }

    #[test]
    fn syllables_are_sung_one_after_the_other() {
        let e = at("{\\k50}Sa{\\kf100}lom{\\ko20}!", 0.0);
        let sung: Vec<_> = e
            .runs
            .iter()
            .filter_map(|r| r.look.sung)
            .map(|s| (s.from, s.to, s.how))
            .collect();
        assert_eq!(
            sung,
            [
                (0.0, 500.0, Sing::Whole),
                (500.0, 1500.0, Sing::Sweep),
                (1500.0, 1700.0, Sing::Outline)
            ]
        );
        assert_eq!(e.changes, [(0.0, 0.0), (500.0, 1500.0), (1500.0, 1500.0)]);
    }

    #[test]
    fn shapes_are_read() {
        let s = |text| shapes(text, point).bounds();
        assert_eq!(s("m 0 0 l 100 0 100 50 0 50"), Some([0.0, 0.0, 100.0, 50.0]));
        let curve = s("m0 0l10 0 10 5b10 9 4 9 4 5").unwrap();
        assert!((curve[3] - 8.0).abs() < 0.05, "{curve:?}");
        let round = s("m 0 0 s 30 0 30 30 0 30 c").unwrap();
        assert!(round[2] > 20.0 && round[2] < 30.0, "{round:?}");
        assert_eq!(s("Shakl"), None);
        s("m 1 b 2 s p c 1 1 1 1 1 1 1 1 n l");
    }
}
