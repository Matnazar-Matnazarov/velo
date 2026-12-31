//! Immediate-mode 2D layer drawn over the video: anti-aliased shapes (signed
//! distance fields, crisp at any scale), text from a glyph atlas and small
//! pictures from a second one. A whole overlay is one instanced draw call.

use std::borrow::Cow;
use std::collections::HashMap;

pub use crate::icons::Icon;
use crate::view::Turn;

/// The font of the interface.
pub const FONT: &[u8] = include_bytes!("../assets/ui.ttf");
const ATLAS: u32 = 1024;

/// The picture atlas: a grid of equal tiles on the left, and one bigger
/// picture that moves (a preview playing) in the top right corner.
const IMAGES: (u32, u32) = (2048, 1024);
/// Size of a tile in pixels.
pub const TILE: (u32, u32) = (256, 144);
const TILE_COLUMNS: u32 = 6;
/// How many tiles there is room for.
pub const TILES: usize = (TILE_COLUMNS * (IMAGES.1 / TILE.1)) as usize;
const PREVIEW_AT: (u32, u32) = (1536, 0);
/// Longest side of the preview picture.
pub const PREVIEW_MAX: u32 = 512;

/// The atlas of subtitles: as high as it has to be, but not higher than all
/// graphics cards can.
const CAPTIONS: (u32, u32) = (4096, 256);
const CAPTIONS_MOST: u32 = 4096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    pub fn grow(&self, d: f32) -> Rect {
        Rect::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// Straight (non-premultiplied) RGBA, 0..1.
pub type Color = [f32; 4];

pub fn rgba(hex: u32, alpha: f32) -> Color {
    [
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
        alpha,
    ]
}

#[repr(u32)]
#[derive(Clone, Copy)]
enum Kind {
    RoundRect = 0,
    Glyph = 1,
    Triangle = 2,
    /// Vertical gradient, alpha factors `extra` (top) to `params.w` (bottom).
    Gradient = 3,
    /// Ring (stroke) of width `extra`.
    Ring = 4,
    /// Part of the picture atlas with rounded corners.
    Image = 5,
    /// Rounded box whose edge fades out over `extra` on both sides.
    Shadow = 6,
    /// Part of the subtitle atlas, whose colours are multiplied by their
    /// opacity already.
    Caption = 7,
}

/// A picture that lies over the video, as subtitles do.
#[derive(Clone, Copy)]
pub struct Caption<'a> {
    /// The same for the same picture only.
    pub id: u64,
    pub size: (u32, u32),
    /// Its colours are multiplied by the opacity.
    pub rgba: &'a [u8],
    /// Its left upper corner, in pixels of the screen.
    pub at: (f32, f32),
    /// How many times larger it is than what is given.
    pub scale: f32,
    pub alpha: f32,
    /// Left, top, right and bottom of where it may be seen.
    pub within: Option<[f32; 4]>,
}

/// Where the subtitles are in their atlas.
#[derive(Default)]
struct Captions {
    /// 0 until there are any.
    height: u32,
    /// By id: left upper corner and size.
    placed: Vec<(u64, [u32; 4])>,
    /// Where the next one goes, and how high its row is.
    shelf: (u32, u32, u32),
}

impl Captions {
    /// A free place for a picture of `size`, if there is one.
    fn place(&mut self, (w, h): (u32, u32), height: u32) -> Option<(u32, u32)> {
        let (mut x, mut y, mut row) = self.shelf;
        if x + w > CAPTIONS.0 {
            (x, y, row) = (0, y + row, 0);
        }
        if w > CAPTIONS.0 || y + h > height {
            return None;
        }
        // A pixel apart, as they are filtered when they move.
        self.shelf = (x + w + 1, y, row.max(h + 1));
        Some((x, y))
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Inst {
    rect: [f32; 4],
    color: [f32; 4],
    /// radius, kind, extra, unused
    params: [f32; 4],
    uv: [f32; 4],
}

#[derive(Clone, Copy)]
struct Glyph {
    uv: [f32; 4],
    /// Bitmap size and offset from the pen position (y down, baseline at 0).
    w: f32,
    h: f32,
    ox: f32,
    oy: f32,
    advance: f32,
}

fn font() -> &'static fontdue::Font {
    static SHARED: std::sync::OnceLock<fontdue::Font> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        // Substitutions are for shaping text by glyph number, which is not done here.
        let settings = fontdue::FontSettings { load_substitutions: false, ..Default::default() };
        fontdue::Font::from_bytes(FONT, settings).expect("embedded font is valid")
    })
}

/// Whether the built-in font can show `c`.
pub fn has_letter(c: char) -> bool {
    font().lookup_glyph_index(c) != 0
}

/// Width of a word at `size`, without a window to draw it in.
pub fn word_width(s: &str, size: f32) -> f32 {
    s.chars().map(|c| font().metrics(c, size).advance_width).sum()
}

/// Collects shapes and text for one frame.
pub struct Painter {
    insts: Vec<Inst>,
    glyphs: HashMap<(char, u32), Option<Glyph>>,
    /// Pixels to upload to the atlas before drawing: (x, y, w, h, data).
    pending: Vec<(u32, u32, u32, u32, Vec<u8>)>,
    shelf: (u32, u32, u32),
    atlas_reset: bool,
    /// The same for the picture atlas: (x, y, w, h, RGBA).
    images: Vec<(u32, u32, u32, u32, Vec<u8>)>,
    /// Size of the preview picture last given.
    preview: (u32, u32),
    captions: Captions,
    /// The same for the atlas of subtitles.
    written: Vec<(u32, u32, u32, u32, Vec<u8>)>,
    pub scale: f32,
}

impl Default for Painter {
    fn default() -> Self {
        Self::new()
    }
}

impl Painter {
    pub fn new() -> Self {
        Self {
            insts: Vec::with_capacity(256),
            glyphs: HashMap::new(),
            pending: Vec::new(),
            shelf: (1, 1, 0),
            atlas_reset: false,
            images: Vec::new(),
            preview: (0, 0),
            captions: Captions::default(),
            written: Vec::new(),
            scale: 1.0,
        }
    }

    pub fn clear(&mut self) {
        self.insts.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.insts.is_empty()
    }

    fn push(&mut self, r: Rect, color: Color, radius: f32, kind: Kind, extra: f32, uv: [f32; 4]) {
        if color[3] <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
            return;
        }
        self.insts.push(Inst {
            rect: [r.x, r.y, r.w, r.h],
            color,
            params: [radius, kind as u32 as f32, extra, 0.0],
            uv,
        });
    }

    pub fn rect(&mut self, r: Rect, radius: f32, color: Color) {
        self.push(r, color, radius.min(r.w / 2.0).min(r.h / 2.0), Kind::RoundRect, 0.0, [0.0; 4]);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Color) {
        self.rect(Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0), radius, color);
    }

    pub fn ring(&mut self, cx: f32, cy: f32, radius: f32, width: f32, color: Color) {
        let r = Rect::new(cx - radius, cy - radius, radius * 2.0, radius * 2.0);
        self.push(r, color, radius, Kind::Ring, width, [0.0; 4]);
    }

    /// Soft shadow of a box `r` with corners of `radius`, reaching `blur` out.
    pub fn shadow(&mut self, r: Rect, radius: f32, blur: f32, color: Color) {
        self.push(r, color, radius, Kind::Shadow, blur, [0.0; 4]);
    }

    /// `icon` in a square of `size` around a point.
    pub fn icon(&mut self, icon: Icon, (cx, cy): (f32, f32), size: f32, color: Color) {
        let px = (size * self.scale).round().max(1.0) as u32;
        let Some(g) = self.glyph(icon.letter(), px) else { return };
        // On whole pixels, so it is as sharp as it was drawn.
        let at = |c: f32| (c * self.scale - g.w / 2.0).round() / self.scale;
        let r = Rect::new(at(cx), at(cy), g.w / self.scale, g.h / self.scale);
        self.push(r, color, 0.0, Kind::Glyph, 0.0, g.uv);
    }

    /// Triangle filling `r`, pointing right (`dir` = 1) or left (`dir` = -1).
    pub fn triangle(&mut self, r: Rect, dir: f32, color: Color) {
        self.push(r, color, 0.0, Kind::Triangle, dir, [0.0; 4]);
    }

    /// Vertical fade: `top * color.a` at the top edge to `bottom * color.a`
    /// at the bottom edge, in a box with corners of `radius`.
    pub fn gradient(&mut self, r: Rect, radius: f32, color: Color, top: f32, bottom: f32) {
        self.push(r, color, radius, Kind::Gradient, top, [0.0; 4]);
        if let Some(last) = self.insts.last_mut() {
            last.params[3] = bottom;
        }
    }

    fn put_image(&mut self, at: (u32, u32), size: (u32, u32), rgba: Vec<u8>) {
        debug_assert_eq!(rgba.len(), (size.0 * size.1 * 4) as usize);
        // Not drawn since the last one for this place: that one is not needed.
        self.images.retain(|i| (i.0, i.1) != at);
        self.images.push((at.0, at.1, size.0, size.1, rgba));
    }

    /// Fills tile `slot` (below [`TILES`]) with a picture of size [`TILE`].
    pub fn set_tile(&mut self, slot: usize, rgba: Vec<u8>) {
        self.put_image(tile_at(slot), TILE, rgba);
    }

    /// Sets the preview picture, at most [`PREVIEW_MAX`] on each side.
    pub fn set_preview(&mut self, size: (u32, u32), rgba: Vec<u8>) {
        self.preview = size;
        self.put_image(PREVIEW_AT, size, rgba);
    }

    /// Draws a tile, cut to the shape of `r`.
    pub fn tile(&mut self, slot: usize, r: Rect, radius: f32, alpha: f32) {
        self.turned_tile(slot, r, radius, alpha, Turn::default());
    }

    /// Draws a tile turned, cut to the shape of `r`.
    pub fn turned_tile(&mut self, slot: usize, r: Rect, radius: f32, alpha: f32, turn: Turn) {
        let shape = if turn.sideways() { r.h / r.w.max(1.0) } else { r.w / r.h.max(1.0) };
        let part = crop((TILE.0 as f32, TILE.1 as f32), shape);
        self.image(tile_at(slot), part, r, radius, alpha, turn);
    }

    /// Draws all of a tile turned, pulled into the shape of `r`: for pictures
    /// that were squeezed into it.
    pub fn whole_tile(&mut self, slot: usize, r: Rect, radius: f32, alpha: f32, turn: Turn) {
        self.image(tile_at(slot), (0.0, 0.0, TILE.0 as f32, TILE.1 as f32), r, radius, alpha, turn);
    }

    /// Draws subtitles, the first below the others.
    pub fn captions(&mut self, all: &[Caption]) {
        if !self.place_captions(all) {
            // Most in the atlas are of no use any more: start over, in a
            // larger one if need be.
            let mut height = self.captions.height.max(CAPTIONS.1);
            loop {
                self.captions = Captions { height, ..Captions::default() };
                self.written.clear();
                if self.place_captions(all) || height >= CAPTIONS_MOST {
                    break;
                }
                height *= 2;
            }
        }
        for c in all {
            let Some(&(_, [x, y, w, h])) = self.captions.placed.iter().find(|p| p.0 == c.id) else { continue };
            let (x0, y0) = c.at;
            let all = [x0, y0, x0 + w as f32 * c.scale, y0 + h as f32 * c.scale];
            let b = c.within.map_or(all, |b| [all[0].max(b[0]), all[1].max(b[1]), all[2].min(b[2]), all[3].min(b[3])]);
            let u = |sx: f32| (x as f32 + (sx - x0) / c.scale) / CAPTIONS.0 as f32;
            let v = |sy: f32| (y as f32 + (sy - y0) / c.scale) / self.captions.height as f32;
            let uv = [u(b[0]), v(b[1]), u(b[2]), v(b[3])];
            let k = 1.0 / self.scale;
            let r = Rect::new(b[0] * k, b[1] * k, (b[2] - b[0]) * k, (b[3] - b[1]) * k);
            self.push(r, [1.0, 1.0, 1.0, c.alpha], 0.0, Kind::Caption, 0.0, uv);
        }
    }

    /// Puts the new ones of `all` into the atlas; `false` if it is full.
    fn place_captions(&mut self, all: &[Caption]) -> bool {
        for c in all {
            if self.captions.placed.iter().any(|p| p.0 == c.id) {
                continue;
            }
            let Some((x, y)) = self.captions.place(c.size, self.captions.height) else { return false };
            self.captions.placed.push((c.id, [x, y, c.size.0, c.size.1]));
            self.written.push((x, y, c.size.0, c.size.1, c.rgba.to_vec()));
        }
        true
    }

    /// Forgets all subtitles, which frees their memory.
    pub fn forget_captions(&mut self) {
        self.captions = Captions::default();
        self.written.clear();
    }

    /// Draws the preview picture, cut to the shape of `r`.
    pub fn preview(&mut self, r: Rect, radius: f32, alpha: f32) {
        if self.preview.0 > 0 && self.preview.1 > 0 {
            let part = crop((self.preview.0 as f32, self.preview.1 as f32), r.w / r.h.max(1.0));
            self.image(PREVIEW_AT, part, r, radius, alpha, Turn::default());
        }
    }

    /// Draws the part (x, y, w, h) of the picture at `at` in the atlas.
    fn image(
        &mut self,
        at: (u32, u32),
        (x, y, w, h): (f32, f32, f32, f32),
        r: Rect,
        radius: f32,
        alpha: f32,
        turn: Turn,
    ) {
        // Half a texel inside, so filtering never reaches the neighbours.
        let u = |v: f32| (at.0 as f32 + v) / IMAGES.0 as f32;
        let v = |t: f32| (at.1 as f32 + t) / IMAGES.1 as f32;
        let (us, vs) = ([u(x + 0.5), u(x + w - 0.5)], [v(y + 0.5), v(y + h - 0.5)]);
        // Each axis of the picture runs along one of the screen, maybe backwards.
        let m = turn.matrix();
        let [u0, u1] = if m[0] + m[1] < 0.0 { [us[1], us[0]] } else { us };
        let [v0, v1] = if m[2] + m[3] < 0.0 { [vs[1], vs[0]] } else { vs };
        let sideways = if turn.sideways() { 1.0 } else { 0.0 };
        self.push(r, [1.0, 1.0, 1.0, alpha], radius, Kind::Image, sideways, [u0, v0, u1, v1]);
    }

    fn glyph(&mut self, c: char, px: u32) -> Option<Glyph> {
        if let Some(g) = self.glyphs.get(&(c, px)) {
            return *g;
        }
        let ((w, h), (ox, oy), advance, bitmap) = match Icon::of_letter(c) {
            Some(icon) => ((px, px), (0.0, 0.0), px as f32, icon.rasterize(px)),
            None => {
                let (m, bitmap) = font().rasterize(c, px as f32);
                let at = (m.xmin as f32, -(m.height as f32 + m.ymin as f32));
                ((m.width as u32, m.height as u32), at, m.advance_width, bitmap)
            }
        };
        let g = if w > 0 && h > 0 {
            let (mut x, mut y, mut row_h) = self.shelf;
            if x + w + 1 > ATLAS {
                x = 1;
                y += row_h + 1;
                row_h = 0;
            }
            if y + h + 1 > ATLAS {
                // Full: start over. Glyphs are re-rasterised on demand.
                self.glyphs.clear();
                self.pending.clear();
                self.atlas_reset = true;
                self.shelf = (1, 1, 0);
                return self.glyph(c, px);
            }
            self.pending.push((x, y, w, h, bitmap));
            self.shelf = (x + w + 1, y, row_h.max(h));
            let a = ATLAS as f32;
            Some(Glyph {
                uv: [x as f32 / a, y as f32 / a, (x + w) as f32 / a, (y + h) as f32 / a],
                w: w as f32,
                h: h as f32,
                ox,
                oy,
                advance,
            })
        } else {
            Some(Glyph { uv: [0.0; 4], w: 0.0, h: 0.0, ox: 0.0, oy: 0.0, advance })
        };
        self.glyphs.insert((c, px), g);
        g
    }

    /// Width of `s` at `size` logical pixels. Digits use one fixed width so
    /// changing numbers (timecodes) do not jitter.
    pub fn measure(&mut self, s: &str, size: f32) -> f32 {
        let px = (size * self.scale).round().max(1.0) as u32;
        let digit = self.digit_advance(px);
        let mut w = 0.0;
        let mut prev = None;
        for c in s.chars() {
            if let Some(p) = prev {
                w += font().horizontal_kern(p, c, px as f32).unwrap_or(0.0);
            }
            w += if c.is_ascii_digit() { digit } else { self.glyph(c, px).map_or(0.0, |g| g.advance) };
            prev = Some(c);
        }
        w / self.scale
    }

    fn digit_advance(&mut self, px: u32) -> f32 {
        ('0'..='9').filter_map(|d| self.glyph(d, px)).map(|g| g.advance).fold(0.0, f32::max)
    }

    /// Draws `s` with its baseline at `y`; returns the width drawn.
    pub fn text(&mut self, x: f32, y: f32, s: &str, size: f32, color: Color) -> f32 {
        let px = (size * self.scale).round().max(1.0) as u32;
        let digit = self.digit_advance(px);
        let k = 1.0 / self.scale;
        let mut pen = x * self.scale;
        let base = (y * self.scale).round();
        let mut prev = None;
        for c in s.chars() {
            if let Some(p) = prev {
                pen += font().horizontal_kern(p, c, px as f32).unwrap_or(0.0);
            }
            let Some(g) = self.glyph(c, px) else { continue };
            let adv = if c.is_ascii_digit() { digit } else { g.advance };
            // Centre digits in their fixed cell.
            let shift = if c.is_ascii_digit() { (digit - g.advance) / 2.0 } else { 0.0 };
            if g.w > 0.0 {
                let gx = (pen + shift + g.ox).round();
                let gy = base + g.oy;
                self.push(Rect::new(gx * k, gy * k, g.w * k, g.h * k), color, 0.0, Kind::Glyph, 0.0, g.uv);
            }
            pen += adv;
            prev = Some(c);
        }
        pen * k - x
    }

    /// Text shortened with an ellipsis to fit `max_w`.
    pub fn text_fit(&mut self, x: f32, y: f32, s: &str, size: f32, max_w: f32, color: Color) -> f32 {
        if self.measure(s, size) <= max_w {
            return self.text(x, y, s, size, color);
        }
        // The longest beginning that fits, found by halving.
        let ends: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
        let cut = |n: usize| format!("{}…", s[..ends[n]].trim_end());
        let (mut fits, mut too_long) = (0, ends.len());
        while too_long - fits > 1 {
            let mid = (fits + too_long) / 2;
            if self.measure(&cut(mid), size) <= max_w { fits = mid } else { too_long = mid }
        }
        if fits == 0 { 0.0 } else { self.text(x, y, &cut(fits), size, color) }
    }
}

/// Corner of tile `slot` in the picture atlas.
fn tile_at(slot: usize) -> (u32, u32) {
    let i = slot as u32 % TILES as u32;
    (i % TILE_COLUMNS * TILE.0, i / TILE_COLUMNS * TILE.1)
}

/// The part (x, y, w, h) of a picture of `size` that fills the shape `aspect`
/// (width / height). Tall pictures keep more of the top, where faces are.
pub fn crop((w, h): (f32, f32), aspect: f32) -> (f32, f32, f32, f32) {
    let (cw, ch) = ((h * aspect).min(w), (w / aspect.max(1e-3)).min(h));
    ((w - cw) / 2.0, (h - ch) * 0.35, cw, ch)
}

const SHADER: &str = r#"
struct Screen { size: vec4<f32> };
@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var images: texture_2d<f32>;
@group(0) @binding(4) var filtered: sampler;
@group(0) @binding(5) var captions: texture_2d<f32>;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) params: vec4<f32>,
    @location(3) uv: vec4<f32>,
};
struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) half: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) params: vec4<f32>,
    @location(4) uv: vec2<f32>,
    @location(5) t: f32,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    // One pixel of margin for anti-aliasing (none for glyphs and pictures,
    // whose texture coordinates are exact).
    let exact = i.params.y == 1.0 || i.params.y == 5.0 || i.params.y == 7.0;
    let pad = select(select(1.0, i.params.z, i.params.y == 6.0), 0.0, exact);
    let p = i.rect.xy - vec2<f32>(pad) + corner * (i.rect.zw + vec2<f32>(2.0 * pad));
    var o: Out;
    let ndc = p * screen.size.z / screen.size.xy * 2.0 - 1.0;
    o.pos = vec4<f32>(ndc.x, -ndc.y, 0.0, 1.0);
    o.half = i.rect.zw * 0.5;
    o.local = (p - i.rect.xy) - o.half;
    o.color = i.color;
    o.params = i.params;
    // Pictures may lie on their side.
    let along = select(corner, corner.yx, i.params.y == 5.0 && i.params.z > 0.5);
    o.uv = mix(i.uv.xy, i.uv.zw, along);
    // rect.w is the height.
    o.t = clamp((p.y - i.rect.y) / max(i.rect.w, 1.0), 0.0, 1.0);
    return o;
}

fn sd_rrect(p: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - half + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn edge(p: vec2<f32>, a: vec2<f32>, b: vec2<f32>) -> f32 {
    // Distance from p to the line a->b, positive on the interior side.
    let e = b - a;
    return (e.x * (p.y - a.y) - e.y * (p.x - a.x)) / length(e);
}

@fragment
fn fs(o: Out) -> @location(0) vec4<f32> {
    let kind = o.params.y;
    if kind == 7.0 {
        return textureSampleLevel(captions, filtered, o.uv, 0.0) * o.color.a;
    }
    // Distances are in logical pixels; scale to physical for a 1-device-pixel edge.
    let px = screen.size.z;
    var a = 1.0;
    var rgb = o.color.rgb;
    if kind == 1.0 {
        a = textureSample(atlas, samp, o.uv).r;
    } else if kind == 2.0 {
        // Right-pointing triangle; mirrored for dir = -1.
        let h = o.half;
        let q = o.local * vec2<f32>(o.params.z, 1.0);
        let pa = vec2<f32>(-h.x, -h.y);
        let pb = vec2<f32>(h.x, 0.0);
        let pc = vec2<f32>(-h.x, h.y);
        let inside = min(min(edge(q, pa, pb), edge(q, pb, pc)), edge(q, pc, pa));
        a = clamp(0.5 + inside * px, 0.0, 1.0);
    } else if kind == 3.0 {
        a = mix(o.params.z, o.params.w, o.t) * clamp(0.5 - sd_rrect(o.local, o.half, o.params.x) * px, 0.0, 1.0);
    } else if kind == 4.0 {
        let d = abs(length(o.local) - (o.params.x - o.params.z * 0.5)) - o.params.z * 0.5;
        a = clamp(0.5 - d * px, 0.0, 1.0);
    } else if kind == 5.0 {
        rgb = textureSampleLevel(images, filtered, o.uv, 0.0).rgb;
        a = clamp(0.5 - sd_rrect(o.local, o.half, o.params.x) * px, 0.0, 1.0);
    } else if kind == 6.0 {
        let d = sd_rrect(o.local, o.half, o.params.x) / o.params.z;
        let f = clamp(0.5 - 0.5 * d, 0.0, 1.0);
        a = f * f;
    } else {
        let d = sd_rrect(o.local, o.half, o.params.x);
        a = clamp(0.5 - d * px, 0.0, 1.0);
    }
    let alpha = o.color.a * a;
    return vec4<f32>(rgb * alpha, alpha);
}
"#;

/// GPU side of the overlay.
pub struct UiPipeline {
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    layout: wgpu::BindGroupLayout,
    screen: wgpu::Buffer,
    /// What `screen` holds.
    screen_is: [f32; 4],
    atlas: wgpu::Texture,
    /// The atlases of pictures and of subtitles; as small as can be until there
    /// are any.
    images: wgpu::Texture,
    captions: wgpu::Texture,
    samplers: [wgpu::Sampler; 2],
    instances: wgpu::Buffer,
    capacity: usize,
}

impl UiPipeline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let sampled = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture(1),
                sampled(2),
                texture(3),
                sampled(4),
                texture(5),
            ],
        });
        let screen = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let atlas = Self::make_texture(device, "ui atlas", (ATLAS, ATLAS), wgpu::TextureFormat::R8Unorm);
        let images = Self::make_texture(device, "ui images", (1, 1), wgpu::TextureFormat::Rgba8Unorm);
        let captions = Self::make_texture(device, "ui captions", (1, 1), wgpu::TextureFormat::Rgba8Unorm);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ui"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let filtered = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ui images"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let samplers = [sampler, filtered];
        let bind = Self::make_bind(device, &layout, &screen, [&atlas, &images, &captions], &samplers);
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let attrs = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Inst>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &attrs,
                })],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let capacity = 512;
        let instances = Self::make_instances(device, capacity);
        Self {
            pipeline,
            bind,
            layout,
            screen,
            screen_is: [0.0; 4],
            atlas,
            images,
            captions,
            samplers,
            instances,
            capacity,
        }
    }

    fn make_texture(
        device: &wgpu::Device,
        label: &str,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    fn make_bind(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        screen: &wgpu::Buffer,
        [atlas, images, captions]: [&wgpu::Texture; 3],
        samplers: &[wgpu::Sampler; 2],
    ) -> wgpu::BindGroup {
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: screen.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view(atlas)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&samplers[0]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view(images)) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&samplers[1]) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&view(captions)) },
            ],
        })
    }

    fn make_instances(device: &wgpu::Device, n: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ui instances"),
            size: (n * std::mem::size_of::<Inst>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Uploads glyphs and instances; call before the render pass.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        painter: &mut Painter,
        size: (u32, u32),
    ) {
        if painter.atlas_reset {
            painter.atlas_reset = false;
        }
        let write = |texture: &wgpu::Texture, (x, y, w, h): (u32, u32, u32, u32), bytes: u32, data: &[u8]| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * bytes), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        };
        for (x, y, w, h, data) in painter.pending.drain(..) {
            write(&self.atlas, (x, y, w, h), 1, &data);
        }
        // Many megabytes, so only made for those who look at pictures, and for
        // videos with subtitles. They are gamma-encoded like everything else
        // drawn here.
        let made = |label, size| Self::make_texture(device, label, size, wgpu::TextureFormat::Rgba8Unorm);
        let mut other = false;
        if !painter.images.is_empty() && self.images.width() == 1 {
            self.images = made("ui images", IMAGES);
            other = true;
        }
        let height = painter.captions.height;
        if self.captions.height() != height.max(1) {
            self.captions = made("ui captions", if height == 0 { (1, 1) } else { (CAPTIONS.0, height) });
            other = true;
        }
        if other {
            let textures = [&self.atlas, &self.images, &self.captions];
            self.bind = Self::make_bind(device, &self.layout, &self.screen, textures, &self.samplers);
        }
        for (x, y, w, h, data) in painter.images.drain(..) {
            write(&self.images, (x, y, w, h), 4, &data);
        }
        for (x, y, w, h, data) in painter.written.drain(..) {
            write(&self.captions, (x, y, w, h), 4, &data);
        }
        if painter.insts.is_empty() {
            return;
        }
        let screen = [size.0 as f32, size.1 as f32, painter.scale, 0.0];
        if self.screen_is != screen {
            self.screen_is = screen;
            queue.write_buffer(&self.screen, 0, bytemuck::cast_slice(&screen));
        }
        if painter.insts.len() > self.capacity {
            self.capacity = painter.insts.len().next_power_of_two();
            self.instances = Self::make_instances(device, self.capacity);
        }
        queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&painter.insts));
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, painter: &Painter) {
        if painter.insts.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.set_vertex_buffer(0, self.instances.slice(..));
        pass.draw(0..4, 0..painter.insts.len() as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_have_one_width() {
        let mut p = Painter::new();
        assert!((p.measure("11:11", 14.0) - p.measure("88:88", 14.0)).abs() < 0.01);
    }

    #[test]
    fn ellipsis_fits() {
        let mut p = Painter::new();
        let long = "A very long video file name that will not fit in the title bar.mkv";
        let w = p.text_fit(0.0, 20.0, long, 15.0, 120.0, [1.0; 4]);
        assert!(w <= 120.5, "{w}");
    }

    #[test]
    fn tiles_stay_clear_of_each_other_and_the_preview() {
        let mut seen = std::collections::HashSet::new();
        for slot in 0..TILES {
            let (x, y) = tile_at(slot);
            assert!(seen.insert((x, y)));
            assert!(x + TILE.0 <= PREVIEW_AT.0 && y + TILE.1 <= IMAGES.1);
        }
        assert!(PREVIEW_AT.0 + PREVIEW_MAX <= IMAGES.0 && PREVIEW_AT.1 + PREVIEW_MAX <= IMAGES.1);
    }

    #[test]
    fn crops_to_the_shape_asked_for() {
        assert_eq!(crop((160.0, 90.0), 160.0 / 90.0), (0.0, 0.0, 160.0, 90.0));
        let (x, y, w, h) = crop((160.0, 90.0), 1.0);
        assert_eq!((x, y, w, h), (35.0, 0.0, 90.0, 90.0));
        let (x, y, w, h) = crop((90.0, 160.0), 1.0);
        assert!(x == 0.0 && y > 0.0 && y < 35.0 && (w, h) == (90.0, 90.0));
    }

    #[test]
    fn only_the_latest_preview_waits_for_drawing() {
        let mut p = Painter::new();
        for _ in 0..5 {
            p.set_preview((2, 1), vec![0; 8]);
        }
        p.set_tile(3, vec![0; (TILE.0 * TILE.1 * 4) as usize]);
        assert_eq!(p.images.len(), 2);
    }

    #[test]
    fn subtitles_find_room() {
        let mut p = Painter::new();
        let one = vec![0; 1000 * 100 * 4];
        let large = vec![0; 2000 * 1000 * 4];
        let caption = |id, size, rgba| Caption { id, size, rgba, at: (0.0, 0.0), scale: 1.0, alpha: 1.0, within: None };
        p.captions(&[caption(1, (1000, 100), &one)]);
        p.captions(&[caption(1, (1000, 100), &one), caption(2, (1000, 100), &one)]);
        assert_eq!((p.captions.height, p.written.len()), (CAPTIONS.1, 2));
        // More than one row, but no more than the height they need.
        for id in 3..200 {
            p.captions(&[caption(id, (1000, 100), &one)]);
        }
        assert_eq!(p.captions.height, CAPTIONS.1);
        let all: Vec<Caption> = (300..306).map(|id| caption(id, (2000, 1000), &large[..])).collect();
        p.captions(&all);
        assert_eq!(p.captions.height, 4096);
        let places: Vec<[u32; 4]> = p.captions.placed.iter().map(|p| p.1).collect();
        for (i, a) in places.iter().enumerate() {
            assert!(a[0] + a[2] <= CAPTIONS.0 && a[1] + a[3] <= p.captions.height);
            for b in &places[..i] {
                assert!(a[0] >= b[0] + b[2] || b[0] >= a[0] + a[2] || a[1] >= b[1] + b[3] || b[1] >= a[1] + a[3]);
            }
        }
        // Outside of where it may be seen, nothing is drawn.
        let drawn = p.insts.len();
        p.captions(&[Caption { within: Some([5000.0, 0.0, 6000.0, 9.0]), ..caption(300, (2000, 1000), &large) }]);
        assert_eq!(p.insts.len(), drawn);
        p.forget_captions();
        assert_eq!(p.captions.height, 0);
    }

    #[test]
    fn cyrillic_and_uzbek_letters_render() {
        let mut p = Painter::new();
        assert!(p.measure("Кино — oʻzbekcha", 14.0) > 50.0);
    }
}
