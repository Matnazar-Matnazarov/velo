//! Subtitles that are pictures, as Blu-rays, DVDs and television have them:
//! how they are kept, and how they get onto the screen.

use std::sync::Arc;

use velo_core::ColorSpace;

use crate::draw::{Drawn, Picture};
use crate::shape::Area;
use crate::stage::Screen;

/// No picture in a file is larger on any side.
pub const LARGEST: usize = 4096;

/// Neighbours in a row that have the same colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub long: u16,
    pub color: u8,
}

/// Rows of pixels. Kept as runs, since a film may have thousands of pictures
/// that nearly fill the screen and are mostly empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bitmap {
    pub width: usize,
    pub height: usize,
    /// Row by row; the runs of each are exactly as long as the width.
    runs: Vec<Run>,
}

/// Puts rows together from what a file says, which may be too much or not
/// enough.
pub struct Rows {
    map: Bitmap,
    /// How much of the row there is already.
    at: usize,
    rows: usize,
}

impl Rows {
    pub fn new(width: usize, height: usize) -> Option<Self> {
        let fine = (1..=LARGEST).contains(&width) && (1..=LARGEST).contains(&height);
        fine.then(|| Self { map: Bitmap { width, height, runs: Vec::new() }, at: 0, rows: 0 })
    }

    pub fn is_full(&self) -> bool {
        self.rows == self.map.height
    }

    pub fn push(&mut self, long: usize, color: u8) {
        let long = long.min(self.map.width - self.at);
        if long == 0 || self.is_full() {
            return;
        }
        match self.map.runs.last_mut() {
            Some(r) if self.at > 0 && r.color == color => r.long += long as u16,
            _ => self.map.runs.push(Run { long: long as u16, color }),
        }
        self.at += long;
    }

    pub fn end_row(&mut self) {
        self.push(self.map.width, 0);
        self.rows += !self.is_full() as usize;
        self.at = 0;
    }

    pub fn finish(mut self) -> Bitmap {
        while !self.is_full() {
            self.end_row();
        }
        self.map
    }
}

impl Bitmap {
    /// From one byte per pixel.
    pub fn of(pixels: &[u8], width: usize, height: usize) -> Option<Self> {
        let mut rows = Rows::new(width, height)?;
        for row in pixels.chunks(width) {
            row.iter().for_each(|&c| rows.push(1, c));
            rows.end_row();
        }
        Some(rows.finish())
    }

    /// Every row with its number.
    pub fn rows(&self) -> impl Iterator<Item = (usize, &[Run])> {
        let mut rest = &self.runs[..];
        (0..self.height).map(move |y| {
            let (mut n, mut long) = (0, 0);
            while long < self.width {
                long += rest[n].long as usize;
                n += 1;
            }
            let (row, others) = rest.split_at(n);
            rest = others;
            (y, row)
        })
    }

    /// The part from `(x, y)` on that is this large.
    pub fn part(&self, (x, y): (usize, usize), (width, height): (usize, usize)) -> Option<Self> {
        let mut out = Rows::new(width.min(self.width.checked_sub(x)?), height.min(self.height.checked_sub(y)?))?;
        for (_, row) in self.rows().skip(y).take(height) {
            let mut at = 0;
            for r in row {
                let end = at + r.long as usize;
                out.push(end.saturating_sub(at.max(x)), r.color);
                at = end;
            }
            out.end_row();
        }
        Some(out.finish())
    }

    /// Left, top, right and bottom of what can be seen.
    fn seen(&self, colors: &[[u8; 4]]) -> Option<[usize; 4]> {
        let mut b: Option<[usize; 4]> = None;
        for (y, row) in self.rows() {
            let mut x = 0;
            for r in row {
                let end = x + r.long as usize;
                if alpha(colors, r.color) > 0 {
                    let o = b.unwrap_or([x, y, end, y + 1]);
                    b = Some([o[0].min(x), o[1], o[2].max(end), y + 1]);
                }
                x = end;
            }
        }
        b
    }
}

fn alpha(colors: &[[u8; 4]], i: u8) -> u8 {
    colors.get(i as usize).map_or(0, |c| c[3])
}

/// A picture and where it belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The screen it was made for; `None` for one as large as the video.
    pub screen: Option<(u32, u32)>,
    /// Whether the pixels of that screen are square. On a DVD they are not:
    /// there it is as wide as the picture, whatever shape that has.
    pub square: bool,
    /// Its left upper corner there.
    pub at: (i32, i32),
    pub map: Arc<Bitmap>,
    /// Red, green, blue and opacity.
    pub colors: Arc<[[u8; 4]]>,
}

/// The colours of old television or of new, by how many lines the screen has.
pub fn colors_for(lines: u32) -> ColorSpace {
    if lines > 576 { ColorSpace::Bt709 } else { ColorSpace::Bt601 }
}

impl Image {
    /// Where in the window the part `seen` of it goes.
    fn place(&self, seen: [usize; 4], s: &Screen) -> [f32; 4] {
        let v = s.video;
        let (wide, high) = (v[2] - v[0], v[3] - v[1]);
        let source = (s.source.0.max(1) as f32, s.source.1.max(1) as f32);
        let made_for = self.screen.map_or(source, |(w, h)| (w.max(1) as f32, h.max(1) as f32));
        // Black bars that were cut off the film are often still there for its
        // subtitles.
        let cut =
            made_for.0 >= source.0 && made_for.1 >= source.1 && (made_for.0 == source.0 || made_for.1 == source.1);
        let unit = if self.square {
            let k = (wide / made_for.0).max(high / made_for.1);
            (k, k)
        } else if cut {
            (wide / source.0, high / source.1)
        } else {
            (wide / made_for.0, high / made_for.1)
        };
        let origin = ((v[0] + v[2] - made_for.0 * unit.0) / 2.0, (v[1] + v[3] - made_for.1 * unit.1) / 2.0);
        let x = |x: usize| origin.0 + (self.at.0 as f32 + x as f32) * unit.0;
        let y = |y: usize| origin.1 + (self.at.1 as f32 + y as f32) * unit.1;
        let r = [x(seen[0]), y(seen[1]), x(seen[2]), y(seen[3])];

        // As large as the viewer wants, as long as there is room for it, from
        // the middle of the edge it is at.
        let (w, h) = (r[2] - r[0], r[3] - r[1]);
        let k = s.size.min(s.window.0 / w).min(s.window.1 / h);
        let is_low = r[1] + r[3] > v[1] + v[3];
        let left = ((r[0] + r[2] - w * k) / 2.0).clamp(0.0, (s.window.0 - w * k).max(0.0));
        let top = if is_low { r[3] - h * k } else { r[1] };
        let top = top.clamp(0.0, (s.window.1 - h * k).max(0.0));
        [left, top, left + w * k, top + h * k]
    }

    /// Draws it at the size it has in the window.
    pub fn draw(&self, s: &Screen, id: u64) -> Drawn {
        let seen = self.map.seen(&self.colors).filter(|_| s.video[2] > s.video[0] && s.video[3] > s.video[1]);
        let Some(seen) = seen else { return Drawn { picture: None, block: [0.0; 4], within: None } };
        let block = self.place(seen, s);
        let (x, y) = (block[0].round() as i32, block[1].round() as i32);
        let to = |a: f32, b: f32| ((b - a).round() as usize).clamp(1, LARGEST);
        let (w, h) = (to(block[0], block[2]), to(block[1], block[3]));
        let picture = Picture {
            id,
            area: Area { x0: x, y0: y, x1: x + w as i32, y1: y + h as i32 },
            rgba: self.scaled(seen, (w, h)),
        };
        Drawn { picture: Some(picture), block, within: None }
    }

    /// The part `seen` of it in another size, the colours multiplied by the
    /// opacity.
    fn scaled(&self, seen: [usize; 4], (w, h): (usize, usize)) -> Vec<u8> {
        let colors: Vec<[f32; 4]> = self
            .colors
            .iter()
            .map(|c| {
                let a = c[3] as f32 / 255.0;
                [c[0] as f32 * a, c[1] as f32 * a, c[2] as f32 * a, c[3] as f32]
            })
            .collect();
        let (columns, lines) = (Kernel::new(seen[2] - seen[0], w), Kernel::new(seen[3] - seen[1], h));
        // Rows first, each as soon as its runs are known.
        let mut wide = vec![[0f32; 4]; w * (seen[3] - seen[1])];
        let mut row = vec![[0f32; 4]; seen[2] - seen[0]];
        for (y, runs) in self.map.rows().skip(seen[1]).take(seen[3] - seen[1]) {
            let mut x = 0;
            for r in runs {
                let end = x + r.long as usize;
                let part = x.clamp(seen[0], seen[2]) - seen[0]..end.clamp(seen[0], seen[2]) - seen[0];
                row[part].fill(colors.get(r.color as usize).copied().unwrap_or_default());
                x = end;
            }
            let out = &mut wide[(y - seen[1]) * w..][..w];
            for (o, (from, weights)) in out.iter_mut().zip(columns.each()) {
                let mut sum = [0f32; 4];
                for (p, k) in row[from..].iter().zip(weights) {
                    (0..4).for_each(|c| sum[c] += p[c] * k);
                }
                *o = sum;
            }
        }
        let mut out = vec![0; w * h * 4];
        let mut line = vec![[0f32; 4]; w];
        for (out, (from, weights)) in out.chunks_exact_mut(w * 4).zip(lines.each()) {
            line.fill([0.0; 4]);
            for (row, k) in wide[from * w..].chunks_exact(w).zip(weights) {
                let (line, row) = (line.as_flattened_mut(), row.as_flattened());
                line.iter_mut().zip(row).for_each(|(o, p)| *o += p * k);
            }
            // Most of it is empty.
            for (o, p) in out.as_chunks_mut().0.iter_mut().zip(&line).filter(|(_, p)| p[3] >= 0.5) {
                let most = p[3].min(255.0);
                *o = p.map(|v| (v.max(0.0).min(most) + 0.5) as u8);
            }
        }
        out
    }
}

/// How much of each old pixel goes into every new one along a side.
struct Kernel {
    taps: usize,
    from: Vec<usize>,
    weights: Vec<f32>,
}

impl Kernel {
    /// Catmull-Rom, made wider for a smaller picture so that no line is lost.
    fn new(old: usize, new: usize) -> Self {
        let ratio = old as f32 / new as f32;
        let wide = ratio.max(1.0);
        let taps = ((4.0 * wide).ceil() as usize).min(old);
        let shape = |x: f32| {
            let x = x.abs();
            match x {
                0.0..1.0 => (1.5 * x - 2.5) * x * x + 1.0,
                1.0..2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
                _ => 0.0,
            }
        };
        let (mut from, mut weights) = (Vec::with_capacity(new), Vec::with_capacity(new * taps));
        for i in 0..new {
            let center = (i as f32 + 0.5) * ratio - 0.5;
            let first = ((center - 2.0 * wide).ceil().max(0.0) as usize).min(old - taps);
            let start = weights.len();
            weights.extend((first..first + taps).map(|j| shape((j as f32 - center) / wide)));
            let sum: f32 = weights[start..].iter().sum();
            weights[start..].iter_mut().for_each(|w| *w /= sum);
            from.push(first);
        }
        Self { taps, from, weights }
    }

    fn each(&self) -> impl Iterator<Item = (usize, &[f32])> {
        self.from.iter().copied().zip(self.weights.chunks_exact(self.taps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(window: (f32, f32), video: [f32; 4], source: (u32, u32)) -> Screen {
        Screen { window, video, source, scale: 1.0, size: 1.0, boxed: false }
    }

    /// A white block of this size with an empty edge of two pixels.
    fn block(screen: Option<(u32, u32)>, square: bool, at: (i32, i32), (w, h): (usize, usize)) -> Image {
        let mut pixels = vec![0; (w + 4) * (h + 4)];
        for y in 2..h + 2 {
            pixels[y * (w + 4) + 2..][..w].fill(1);
        }
        let map = Bitmap::of(&pixels, w + 4, h + 4).unwrap().into();
        Image { screen, square, at: (at.0 - 2, at.1 - 2), map, colors: [[0; 4], [255; 4]].into() }
    }

    fn placed(i: &Image, s: &Screen) -> [i32; 4] {
        let a = i.draw(s, 0).picture.unwrap().area;
        [a.x0, a.y0, a.x1, a.y1]
    }

    #[test]
    fn rows_are_as_long_as_they_should_be() {
        let mut r = Rows::new(4, 3).unwrap();
        r.push(2, 7);
        r.push(1, 7);
        r.end_row();
        r.push(9, 5);
        r.end_row();
        let map = r.finish();
        let rows: Vec<Vec<(u16, u8)>> =
            map.rows().map(|(_, r)| r.iter().map(|r| (r.long, r.color)).collect()).collect();
        assert_eq!(rows, [vec![(3, 7), (1, 0)], vec![(4, 5)], vec![(4, 0)]]);
        let part = map.part((2, 0), (9, 2)).unwrap();
        assert_eq!(part, Bitmap::of(&[7, 0, 5, 5], 2, 2).unwrap());
        assert!(Rows::new(0, 1).is_none() && Rows::new(1, LARGEST + 1).is_none());
        assert!(map.part((4, 0), (1, 1)).is_none());
    }

    #[test]
    fn a_picture_goes_where_it_was_made_for() {
        let blu_ray = block(Some((1920, 1080)), true, (800, 900), (320, 60));
        // Half the size, with a bar on the left.
        let s = screen((1000.0, 540.0), [40.0, 0.0, 1000.0, 540.0], (1920, 1080));
        assert_eq!(placed(&blu_ray, &s), [440, 450, 600, 480]);
        // The black bars of the film are cut off: what was on them stays in
        // the window.
        let s = screen((1920.0, 800.0), [0.0, 0.0, 1920.0, 800.0], (1920, 800));
        assert_eq!(placed(&blu_ray, &s), [800, 740, 1120, 800]);
        // With room below it goes there.
        let s = screen((1920.0, 1080.0), [0.0, 140.0, 1920.0, 940.0], (1920, 800));
        assert_eq!(placed(&blu_ray, &s), [800, 900, 1120, 960]);
        // A film that is four by three on a wide disc.
        let s = screen((1440.0, 1080.0), [0.0, 0.0, 1440.0, 1080.0], (1440, 1080));
        assert_eq!(placed(&blu_ray, &s), [560, 900, 880, 960]);
    }

    #[test]
    fn a_dvd_has_the_shape_of_its_picture() {
        let s = screen((1024.0, 576.0), [0.0, 0.0, 1024.0, 576.0], (720, 576));
        let dvd = block(Some((720, 576)), false, (180, 500), (360, 36));
        assert_eq!(placed(&dvd, &s), [256, 500, 768, 536]);
        assert_eq!(placed(&Image { screen: None, ..dvd.clone() }, &s), [256, 500, 768, 536]);
        // Without its black bars, 72 lines on either side.
        let s = screen((1024.0, 432.0), [0.0, 0.0, 1024.0, 432.0], (720, 432));
        assert_eq!(placed(&dvd, &s), [256, 396, 768, 432]);
        let high = Image { at: (178, 298), ..dvd };
        assert_eq!(placed(&high, &s), [256, 228, 768, 264]);
    }

    #[test]
    fn the_viewer_says_how_large() {
        let image = block(Some((1920, 1080)), true, (760, 900), (400, 100));
        let s = screen((1920.0, 1080.0), [0.0, 0.0, 1920.0, 1080.0], (1920, 1080));
        assert_eq!(placed(&image, &Screen { size: 0.5, ..s }), [860, 950, 1060, 1000]);
        // Never larger than the window.
        assert_eq!(placed(&image, &Screen { size: 9.0, ..s }), [0, 520, 1920, 1000]);
    }

    #[test]
    fn sizes_change_without_losing_anything() {
        // Lines one pixel wide, half of the picture.
        let pixels: Vec<u8> = (0..64 * 64).map(|i| (i % 2) as u8).collect();
        let map: Arc<Bitmap> = Bitmap::of(&pixels, 64, 64).unwrap().into();
        let image = Image { screen: None, square: true, at: (0, 0), map, colors: [[0; 4], [200, 100, 0, 255]].into() };
        let small = image.scaled([0, 0, 64, 64], (16, 16));
        let middle = &small[(8 * 16 + 8) * 4..][..4];
        assert!(middle.iter().zip([100, 50, 0, 128]).all(|(a, b)| a.abs_diff(b) <= 3), "{middle:?}");
        // The same size is the same picture.
        let same = image.scaled([0, 0, 64, 64], (64, 64));
        assert_eq!(same[..8], [0, 0, 0, 0, 200, 100, 0, 255]);
        // Never more colour than there is opacity.
        let large = image.scaled([0, 0, 64, 64], (150, 90));
        assert!(large.chunks(4).all(|p| p[0] <= p[3] && p[1] <= p[3]));
    }

    #[test]
    fn nothing_to_see_is_no_picture() {
        let mut image = block(None, true, (0, 0), (4, 4));
        let s = screen((100.0, 100.0), [0.0, 0.0, 100.0, 100.0], (100, 100));
        assert!(image.draw(&s, 0).picture.is_some());
        assert!(image.draw(&Screen { video: [0.0; 4], ..s }, 0).picture.is_none());
        image.colors = [[255, 255, 255, 0]; 2].into();
        assert!(image.draw(&s, 0).picture.is_none());
    }
}
