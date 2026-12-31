//! Lays out the text of a cue and draws it.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use ttf_parser::{Face, GlyphId, OutlineBuilder};

use crate::fonts::Fonts;
use crate::shape::{Area, Cover, Point, Shape, point};
use crate::style::{Clip, Color, Event, Look, Sing, shapes};

/// A pen this many times narrower than the letters are high makes them bold,
const THICK: f32 = 1.0 / 60.0;
/// and this much of their height moves their top when they have to lean.
const LEAN: f32 = 0.2126;
/// How far away the viewer is of what turns in space, in units of the script.
const VIEWER: f32 = 312.5;

/// A finished picture.
pub struct Picture {
    /// No two pictures have the same.
    pub id: u64,
    /// Where it is in the window, in pixels.
    pub area: Area,
    /// Four bytes per pixel, the colours multiplied by the opacity.
    pub rgba: Vec<u8>,
}

/// How the script's units become pixels, and what else is the same for all of
/// a cue.
pub struct Layout {
    /// Where the origin of the script is, and the size of its units.
    pub origin: Point,
    pub unit: (f32, f32),
    /// Pixels in a unit of outlines, shadows and blurs.
    pub pen: f32,
    /// Where text without a place of its own may be: left, top, right, bottom.
    pub room: [f32; 4],
    pub window: (f32, f32),
    /// Added above and below every line, in pixels.
    pub leading: f32,
    /// How round the corners of boxes are, in pixels.
    pub radius: f32,
}

pub struct Drawn {
    pub picture: Option<Picture>,
    /// Where the lines are, with room for outlines: left, top, right and
    /// bottom.
    pub block: [f32; 4],
    /// The only part of the window it may be seen in.
    pub within: Option<[f32; 4]>,
}

#[derive(Clone, Copy, PartialEq)]
enum What {
    Ink,
    Space,
    /// A line ends here.
    End,
}

/// A letter or shape with its foot on the baseline, at the origin.
struct Letter {
    run: usize,
    what: What,
    shape: Shape,
    ahead: f32,
    up: f32,
    down: f32,
    /// Lines may be broken after it.
    breaks: bool,
}

struct Line {
    letters: Range<usize>,
    wide: f32,
    up: f32,
    down: f32,
}

/// Neighbours in a line that look the same.
struct Group {
    run: usize,
    shape: Shape,
    /// Left, top, right and bottom of its part of the line.
    cell: [f32; 4],
    first: bool,
    last: bool,
}

/// Turns the outline of a letter into pixels.
struct Pen<'a> {
    shape: &'a mut Shape,
    k: (f32, f32),
    lean: f32,
}

impl Pen<'_> {
    fn at(&self, x: f32, y: f32) -> Point {
        point((x + self.lean * y) * self.k.0, -y * self.k.1)
    }
}

impl OutlineBuilder for Pen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.shape.move_to(self.at(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.shape.line_to(self.at(x, y));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.shape.quad_to(self.at(x1, y1), self.at(x, y));
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.shape.curve_to(self.at(x1, y1), self.at(x2, y2), self.at(x, y));
    }
    fn close(&mut self) {
        self.shape.close();
    }
}

/// How far letters of a font go above and below the baseline, in its units.
fn heights(face: &Face) -> (f32, f32) {
    // Windows gives a font the size of these two together, and so does
    // SubStation.
    let windows = face
        .tables()
        .os2
        .map(|o| (o.windows_ascender() as f32, -o.windows_descender() as f32));
    windows
        .filter(|(up, down)| up + down > 0.0)
        .unwrap_or((face.ascender() as f32, -face.descender() as f32))
}

/// Not drawn, and nothing is in its place.
pub fn is_nothing(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{fe00}'..='\u{fe0f}')
        || matches!(c, '\u{feff}' | '\u{ad}')
        || c.is_control() && c != '\n'
}

/// Written without spaces, so that lines may end after each of them.
fn is_wide(c: char) -> bool {
    matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}' | '\u{f900}'..='\u{faff}')
        || matches!(c, '\u{ff00}'..='\u{ff60}' | '\u{20000}'..='\u{3ffff}')
}

fn letters(event: &Event, l: &Layout, fonts: &mut Fonts) -> Vec<Letter> {
    // First which font has which letter, as that may mean loading some.
    let mut plan: Vec<(usize, usize, char, usize)> = Vec::new();
    for (i, run) in event.runs.iter().enumerate().filter(|(_, r)| r.look.shapes.is_none()) {
        let first = fonts.find(&run.look.font);
        let mut last = None;
        for c in run.text.chars().filter(|c| !is_nothing(*c)) {
            let font = match (c, last) {
                ('\n' | ' ' | '\u{a0}', _) => first,
                (_, Some((l, font))) if l == c => font,
                _ => fonts.with(c, first, &run.look.font).unwrap_or(first),
            };
            last = Some((c, font));
            plan.push((i, first, c, font));
        }
    }
    let mut faces: Vec<(usize, Option<Face>)> = Vec::new();
    for i in plan.iter().flat_map(|p| [p.1, p.3]) {
        if !faces.iter().any(|f| f.0 == i) {
            faces.push((i, fonts.get(i).face()));
        }
    }
    let face = |i: usize| faces.iter().find(|f| f.0 == i).and_then(|f| f.1.as_ref());

    let mut out = Vec::with_capacity(plan.len());
    let mut plan = plan.into_iter().peekable();
    for (i, run) in event.runs.iter().enumerate() {
        let look = &run.look;
        if let Some(finer) = look.shapes {
            let k = (l.unit.0 * look.scale.0 / finer, l.unit.1 * look.scale.1 / finer);
            let mut shape = shapes(&run.text, |x, y| point(x * k.0, y * k.1));
            let Some(b) = shape.bounds() else { continue };
            // Its top is where its own coordinates begin.
            let down = look.lower * k.1;
            let up = b[3] - b[1] - down;
            shape.map(|p| point(p.x, p.y - up));
            out.push(Letter {
                run: i,
                what: What::Ink,
                shape,
                ahead: b[2] - b[0],
                up,
                down,
                breaks: false,
            });
            continue;
        }
        while let Some((_, first, c, font)) = plan.next_if(|p| p.0 == i) {
            let (Some(first), Some(own)) = (face(first), face(font)) else {
                continue;
            };
            let (up, down) = heights(first);
            let k = look.size * l.unit.1 / (up + down).max(1.0);
            let letter = |what, shape, ahead| Letter {
                run: i,
                what,
                shape,
                ahead,
                up: up * k * look.scale.1 + l.leading,
                down: down * k * look.scale.1 + l.leading,
                breaks: what == What::Space || is_wide(c),
            };
            if c == '\n' {
                out.push(letter(What::End, Shape::default(), 0.0));
                continue;
            }
            // Fonts that stand in for another are as large as that one.
            let k = k * first.units_per_em() as f32 / own.units_per_em().max(1) as f32;
            let k = (k * look.scale.0, k * look.scale.1);
            let id = own.glyph_index(c).unwrap_or(GlyphId(0));
            let ahead = own.glyph_hor_advance(id).unwrap_or(0) as f32 * k.0 + look.spacing * l.unit.0 * look.scale.0;
            let mut shape = Shape::default();
            if c != ' ' && c != '\u{a0}' {
                let lean = if fonts.get(font).slant { LEAN } else { 0.0 };
                own.outline_glyph(
                    id,
                    &mut Pen {
                        shape: &mut shape,
                        k,
                        lean,
                    },
                );
                shape.close();
            }
            out.push(letter(if c == ' ' { What::Space } else { What::Ink }, shape, ahead));
        }
    }
    out
}

/// The lines of a paragraph that is `most` wide.
fn fill(letters: &[Letter], all: Range<usize>, most: f32) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = all.start;
    // Where the line could end, and how wide it is up to here.
    let (mut end, mut wide) = (None, 0.0);
    let mut i = start;
    while i < all.end {
        let l = &letters[i];
        if l.what != What::Space
            && wide + l.ahead > most
            && let Some(e) = end.take()
        {
            lines.push(start..e);
            (start, i, wide) = (e, e, 0.0);
            continue;
        }
        wide += l.ahead;
        i += 1;
        if l.breaks {
            end = Some(i);
        }
    }
    lines.push(start..all.end);
    lines
}

fn lines(letters: &[Letter], most: f32, wrap: u8) -> Vec<Line> {
    let mut out = Vec::new();
    let mut start = 0;
    let ends = letters
        .iter()
        .enumerate()
        .filter(|(_, l)| l.what == What::End)
        .map(|(i, _)| i);
    for end in ends.chain([letters.len()]) {
        let all = start..end;
        start = end + 1;
        let mut parts = if wrap == 2 {
            vec![all.clone()]
        } else {
            fill(letters, all.clone(), most)
        };
        if parts.len() > 1 && wrap != 1 {
            // As narrow as it can be with that many lines: then they are about
            // as long as each other.
            let (mut narrow, mut wide) = (0.0, most);
            for _ in 0..12 {
                let half = (narrow + wide) / 2.0;
                if fill(letters, all.clone(), half).len() > parts.len() {
                    narrow = half
                } else {
                    wide = half
                }
            }
            parts = fill(letters, all.clone(), wide);
        }
        for mut part in parts {
            // Spaces at the ends of a line are not there.
            while part.start < part.end && letters[part.end - 1].what == What::Space {
                part.end -= 1;
            }
            while part.start < part.end && letters[part.start].what == What::Space {
                part.start += 1;
            }
            let high = |l: &[Letter]| l.iter().fold((0f32, 0f32), |h, l| (h.0.max(l.up), h.1.max(l.down)));
            let (up, down) = if part.is_empty() {
                // An empty line is half as high as a full one.
                let near = &letters[end.min(letters.len().saturating_sub(1))..(end + 1).min(letters.len())];
                let h = high(near);
                (h.0 / 2.0, h.1 / 2.0)
            } else {
                high(&letters[part.clone()])
            };
            let wide = letters[part.clone()].iter().map(|l| l.ahead).sum();
            out.push(Line {
                letters: part,
                wide,
                up,
                down,
            });
        }
    }
    out
}

/// Turns and slants what is laid out, as seen on the screen.
fn turned(look: &Look, center: Point, top: f32, l: &Layout) -> Option<impl Fn(Point) -> Point + use<>> {
    if look.turn == [0.0; 3] && look.shear == (0.0, 0.0) {
        return None;
    }
    let [x, y, z] = look.turn.map(|a| a.to_radians().sin_cos());
    let shear = look.shear;
    let viewer = (VIEWER * l.unit.1).max(1.0);
    Some(move |p: Point| {
        let p = point(p.x + shear.0 * (p.y - top), p.y + shear.1 * (p.x - center.x)) - center;
        let (px, py) = (p.x * z.1 + p.y * z.0, p.y * z.1 - p.x * z.0);
        let (py, pz) = (py * x.1, -py * x.0);
        let (px, pz) = (px * y.1 - pz * y.0, px * y.0 + pz * y.1);
        // Nothing comes closer than a tenth of the way to the viewer.
        let near = viewer / (viewer + pz).max(viewer * 0.1);
        center + point(px * near, py * near)
    })
}

/// What has been drawn so far.
struct Canvas {
    area: Area,
    rgba: Vec<u8>,
}

impl Canvas {
    /// Paints `color` over what `cover`, moved by `by`, covers. `share` says
    /// how much of it a column gets.
    fn paint(&mut self, cover: &Cover, by: (i32, i32), color: Color, share: impl Fn(i32) -> f32) {
        let area = cover.area.moved(by.0, by.1).within(self.area);
        if area.is_empty() || color[3] <= 0.0 {
            return;
        }
        // Two channels at a time, with room for their products between them.
        const HALF: u32 = 0x00ff_00ff;
        let [r, g, b] = [color[0], color[1], color[2]].map(|c| (c * 255.0 + 0.5) as u32);
        let (even, odd) = (r | b << 16, g | 255 << 16);
        let part = |old: u32, new: u32, a: u32| {
            let v = old * (255 - a) + new * a + 0x0080_0080;
            (v + (v >> 8 & HALF)) >> 8 & HALF
        };
        let shares: Vec<f32> = (area.x0..area.x1).map(|x| color[3] * 255.0 * share(x)).collect();
        for y in area.y0..area.y1 {
            let from = cover.row(y - by.1, area.x0 - by.0, area.x1 - by.0);
            let start = (y - self.area.y0) as usize * self.area.width() + (area.x0 - self.area.x0) as usize;
            let to = self.rgba.as_chunks_mut::<4>().0[start..].iter_mut();
            for ((to, on), share) in to.zip(from).zip(&shares) {
                // Most of it is empty.
                if *on > 0.0 {
                    let a = (on * share + 0.5) as u32;
                    let old = u32::from_le_bytes(*to);
                    *to = (part(old & HALF, even, a) | part(old >> 8 & HALF, odd, a) << 8).to_le_bytes();
                }
            }
        }
    }

    /// Leaves only what `cover` covers, or what it does not.
    fn cut(&mut self, cover: &Cover, outside: bool) {
        for (to, on) in self.rgba.as_chunks_mut::<4>().0.iter_mut().zip(&cover.on) {
            let keep = if outside { 1.0 - on } else { *on };
            to.iter_mut().for_each(|c| *c = (*c as f32 * keep + 0.5) as u8);
        }
    }
}

pub(crate) fn new_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed)
}

/// Draws a cue as it is `t` milliseconds after its start, where it is then.
pub fn draw(event: &Event, margins: [f32; 3], t: f32, l: &Layout, fonts: &mut Fonts) -> Drawn {
    let letters = letters(event, l, fonts);
    let on_screen = |p: Point| l.origin + point(p.x * l.unit.0, p.y * l.unit.1);
    let (side, height) = ((event.align.clamp(1, 9) - 1) % 3, (event.align.clamp(1, 9) - 1) / 3);
    let (side, height) = (side as f32 / 2.0, 1.0 - height as f32 / 2.0);
    let (left, right) = (l.room[0] + margins[0] * l.unit.0, l.room[2] - margins[1] * l.unit.0);

    let lines = lines(&letters, (right - left).max(l.unit.0), event.wrap);
    let wide = lines.iter().map(|l| l.wide).fold(0.0, f32::max);
    let high: f32 = lines.iter().map(|l| l.up + l.down).sum();
    // The point that stays where it is, whatever the size of the text.
    let anchor = match &event.path {
        Some(p) => on_screen(p.from),
        None => {
            let (top, bottom) = (l.room[1] + margins[2] * l.unit.1, l.room[3] - margins[2] * l.unit.1);
            let y = if height == 0.5 {
                (l.room[1] + l.room[3]) / 2.0
            } else if height == 1.0 {
                bottom
            } else {
                top
            };
            point(left + (right - left) * side, y)
        }
    };
    let (x, mut y) = (anchor.x - wide * side, anchor.y - high * height);
    let block = [x, y, x + wide, y + high];
    let center = event.center.map_or(anchor, on_screen);

    let mut groups: Vec<Group> = Vec::new();
    for line in &lines {
        let mut pen = x + (wide - line.wide) * side;
        let base = y + line.up;
        for (n, i) in line.letters.clone().enumerate() {
            let letter = &letters[i];
            let last = i + 1 == line.letters.end;
            let mut shape = letter.shape.clone();
            shape.map(|p| p + point(pen, base));
            let end = pen + letter.ahead;
            match groups.last_mut() {
                Some(g) if n > 0 && g.run == letter.run => {
                    g.shape.append(&shape);
                    (g.cell[2], g.last) = (end, last);
                }
                _ => {
                    let cell = [pen, base - line.up, end, base + line.down];
                    groups.push(Group {
                        run: letter.run,
                        shape,
                        cell,
                        first: n == 0,
                        last,
                    });
                }
            }
            pen = end;
        }
        y += line.up + line.down;
    }
    paint(event, groups, center, block, t, l, fonts)
}

/// The shapes of a group, ready to be painted.
struct Ready<'a> {
    look: &'a Look,
    ink: Shape,
    cell: [f32; 4],
    /// Widths of the pens that make letters bold and draw their outline.
    thick: f32,
    border: (f32, f32),
    sigma: f32,
    area: Area,
}

fn paint(
    event: &Event,
    groups: Vec<Group>,
    center: Point,
    block: [f32; 4],
    t: f32,
    l: &Layout,
    fonts: &mut Fonts,
) -> Drawn {
    let window = Area::around([0.0, 0.0, l.window.0, l.window.1], (0.0, 0.0));
    // More of it may come into sight, as it moves or makes room for others.
    let limit = match event.path {
        Some(p) => {
            let by = point((p.from.x - p.to.x) * l.unit.0, (p.from.y - p.to.y) * l.unit.1);
            window.with(window.moved(by.x as i32, by.y as i32))
        }
        None => window
            .with(window.moved(0, -window.y1))
            .with(window.moved(0, window.y1)),
    };
    let mut ready: Vec<Ready> = Vec::new();
    // Boxes that look the same are one shape, as they lie on each other.
    let mut boxes: Vec<(&Look, Shape, Area)> = Vec::new();
    for g in groups {
        let look = &event.runs[g.run].look;
        let turn = turned(look, center, g.cell[1], l);
        let border = (look.border.0 * l.pen, look.border.1 * l.pen);
        let sigma = (look.blur * l.pen * 0.85).hypot((look.soften / 2.0).sqrt());
        let reach = Cover::reach(sigma);
        let mut ink = g.shape;
        let font = fonts.find(&look.font);
        let letters = look.shapes.is_none();
        let size = look.size * l.unit.1 * look.scale.1;
        let thick = if letters && fonts.get(font).thicken {
            size * THICK
        } else {
            0.0
        };
        if letters
            && (look.underline || look.strike)
            && let Some(face) = fonts.get(font).face()
        {
            let (up, down) = heights(&face);
            let k = size / (up + down).max(1.0);
            let base = g.cell[1] + l.leading + up * k;
            let marks = [
                (look.underline, face.underline_metrics()),
                (look.strike, face.strikeout_metrics()),
            ];
            for m in marks.into_iter().filter_map(|(on, m)| m.filter(|_| on)) {
                let (y, half) = (base - m.position as f32 * k, (m.thickness as f32 * k).max(1.0) / 2.0);
                let mut line = Shape::default();
                line.add_box([g.cell[0], y - half, g.cell[2], y + half], 0.0);
                // The other way round it would cut letters it crosses.
                ink.append(&line.like(&ink));
            }
        }
        if look.boxed && look.shapes.is_none() {
            let (a, b) = (
                if g.first { border.0 } else { 0.0 },
                if g.last { border.0 } else { 0.0 },
            );
            let mut shape = Shape::default();
            let c = g.cell;
            shape.add_box(
                [c[0] - a, c[1] - border.1, c[2] + b, c[3] + border.1],
                if g.first && g.last { l.radius } else { 0.0 },
            );
            if let Some(f) = &turn {
                shape.map(f);
            }
            let area = shape
                .bounds()
                .map_or(Area::default(), |b| Area::around(b, (reach, reach)))
                .within(limit);
            let same = |o: &&mut (&Look, Shape, Area)| {
                o.0.colors[2..] == look.colors[2..] && o.0.shadow == look.shadow && o.0.blur == look.blur
            };
            match boxes.iter_mut().find(same) {
                Some(b) => {
                    b.1.append(&shape);
                    b.2 = b.2.with(area);
                }
                None => boxes.push((look, shape, area)),
            }
        }
        if let Some(f) = &turn {
            ink.map(f);
        }
        let border = if look.boxed { (0.0, 0.0) } else { border };
        let grow = (border.0 + thick + reach + 1.0, border.1 + thick + reach + 1.0);
        let area = ink
            .bounds()
            .map_or(Area::default(), |b| Area::around(b, grow))
            .within(limit);
        ready.push(Ready {
            look,
            ink,
            cell: g.cell,
            thick,
            border,
            sigma,
            area,
        });
    }

    let moved = |look: &Look| {
        (
            (look.shadow.0 * l.pen).round() as i32,
            (look.shadow.1 * l.pen).round() as i32,
        )
    };
    let areas = ready
        .iter()
        .map(|r| (r.area, r.look))
        .chain(boxes.iter().map(|b| (b.2, b.0)));
    let area = areas.fold(Area::default(), |all, (a, look)| {
        let s = moved(look);
        if a.is_empty() {
            all
        } else {
            all.with(a).with(a.moved(s.0, s.1))
        }
    });
    let mut area = area.within(limit);
    let absolute = |b: &[f32; 4]| {
        let (a, b) = (
            l.origin + point(b[0] * l.unit.0, b[1] * l.unit.1),
            l.origin + point(b[2] * l.unit.0, b[3] * l.unit.1),
        );
        [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)]
    };
    let within = if let Some(Clip::Within(b)) = &event.clip {
        Some(absolute(b))
    } else {
        None
    };
    if let (Some(b), None | Some(crate::style::Path { when: (0.0, 0.0), .. })) = (within, event.path)
        && event.path.is_some()
    {
        area = area.within(Area::around(b, (0.0, 0.0)));
    }
    let pen = event.runs.iter().map(|r| r.look.border.1 * l.pen).fold(0.0, f32::max);
    let block = [block[0], block[1] - pen, block[2], block[3] + pen];
    let none = Drawn {
        picture: None,
        block,
        within,
    };
    // Four screens full is more than anything needs that can be seen, in all
    // or in the parts, which are held at the same time.
    let size = |a: Area| a.width() * a.height();
    let parts: usize = ready.iter().map(|r| size(r.area)).sum();
    if area.is_empty() || size(area).max(parts) > 4 * size(window) {
        return none;
    }

    let mut canvas = Canvas {
        area,
        rgba: vec![0; area.width() * area.height() * 4],
    };
    let all = |_: i32| 1.0;
    let mut covers = Vec::with_capacity(ready.len());
    for (look, shape, area) in &boxes {
        let mut cover = Cover::none(*area);
        cover.fill(shape);
        cover.blur(look.blur * l.pen * 0.85);
        let by = moved(look);
        if by != (0, 0) {
            canvas.paint(&cover, by, look.colors[3], all);
        }
        covers.push(cover);
    }
    // All shadows lie under all outlines, and those under all letters.
    let mut inks = Vec::with_capacity(ready.len());
    for r in &ready {
        let mut ink = Cover::none(r.area);
        ink.fill(&r.ink);
        if r.thick > 0.0 {
            ink.stroke(&r.ink, (r.thick, r.thick));
        }
        let outlined = r.border.0 > 0.0 || r.border.1 > 0.0;
        let outline = outlined.then(|| {
            let mut o = ink.clone();
            o.stroke(&r.ink, (r.border.0 + r.thick, r.border.1 + r.thick));
            o.blur(r.sigma);
            o
        });
        if !outlined {
            ink.blur(r.sigma);
        }
        let by = moved(r.look);
        if by != (0, 0) && !r.look.boxed {
            canvas.paint(
                outline.as_ref().filter(|_| !waits(r.look, t)).unwrap_or(&ink),
                by,
                r.look.colors[3],
                all,
            );
        }
        inks.push((ink, outline));
    }
    for (cover, (look, ..)) in covers.iter().zip(&boxes) {
        canvas.paint(cover, (0, 0), look.colors[2], all);
    }
    for (r, (ink, outline)) in ready.iter().zip(&mut inks) {
        let Some(o) = outline.as_mut().filter(|_| !waits(r.look, t)) else {
            continue;
        };
        if r.look.colors[0][3] < 1.0 {
            // It would be seen through the letters.
            o.on.iter_mut().zip(&ink.on).for_each(|(o, i)| *o = (*o - i).max(0.0));
        }
        canvas.paint(o, (0, 0), r.look.colors[2], all);
    }
    for (r, (ink, _)) in ready.iter().zip(&inks) {
        let [now, later, ..] = r.look.colors;
        match r.look.sung.filter(|s| t < s.to.max(s.from)) {
            Some(s) if t < s.from => canvas.paint(ink, (0, 0), later, all),
            Some(s) if s.how == Sing::Sweep => {
                let at = r.cell[0] + (r.cell[2] - r.cell[0]) * (t - s.from) / (s.to - s.from).max(1.0);
                let done = |x: i32| (at - x as f32).clamp(0.0, 1.0);
                canvas.paint(ink, (0, 0), later, |x| 1.0 - done(x));
                canvas.paint(ink, (0, 0), now, done);
            }
            _ => canvas.paint(ink, (0, 0), now, all),
        }
    }
    let shape = match &event.clip {
        Some(Clip::Shape(s, finer, outside)) => Some((
            shapes(s, |x, y| l.origin + point(x / finer * l.unit.0, y / finer * l.unit.1)),
            *outside,
        )),
        Some(Clip::Outside(b)) => {
            let mut s = Shape::default();
            s.add_box(absolute(b), 0.0);
            Some((s, true))
        }
        _ => None,
    };
    if let Some((shape, outside)) = shape {
        let mut cover = Cover::none(area);
        cover.fill(&shape);
        canvas.cut(&cover, outside);
    }
    Drawn {
        picture: Some(Picture {
            id: new_id(),
            area,
            rgba: canvas.rgba,
        }),
        ..none
    }
}

/// Letters that get their outline when they are sung have none yet.
fn waits(look: &Look, t: f32) -> bool {
    look.sung.is_some_and(|s| s.how == Sing::Outline && t < s.from)
}
