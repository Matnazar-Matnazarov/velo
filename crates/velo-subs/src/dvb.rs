//! Subtitles of European television (DVB): a page is made of regions, which
//! are painted with objects.

use std::collections::HashMap;
use std::sync::Arc;

use velo_core::Micros;

use crate::image::{Bitmap, Image, LARGEST, colors_for};
use crate::pgs::Page;

struct Region {
    size: (usize, usize),
    /// Bits per pixel that its colours have.
    depth: u8,
    table: u8,
    /// Objects, and where they go.
    objects: Vec<(u16, usize, usize)>,
    pixels: Vec<u8>,
}

#[derive(Default)]
pub struct Dvb {
    /// The numbers of the page that is wanted and of the one it shares things
    /// with; `None` to take any.
    pages: Option<[u16; 2]>,
    screen: Option<(u32, u32)>,
    /// Where on it the page begins.
    corner: (i32, i32),
    regions: HashMap<u8, Region>,
    /// Colours for 2, 4 and 8 bits.
    tables: HashMap<u8, [Vec<[u8; 4]>; 3]>,
    now: Option<Composition>,
}

/// The page that is being described.
struct Composition {
    start: Micros,
    long: Micros,
    /// Regions, and where they go.
    placed: Vec<(u8, i32, i32)>,
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: usize) -> Option<usize> {
        (0..n).try_fold(0, |v, _| {
            let b = *self.data.get(self.at / 8)? >> (7 - self.at % 8) & 1;
            self.at += 1;
            Some(v << 1 | b as usize)
        })
    }
}

fn word(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]) as usize)
}

impl Dvb {
    /// `about` has the numbers of the pages, as the file describes the stream.
    pub fn new(about: &[u8]) -> Self {
        let pages = word(about, 0).zip(word(about, 2)).map(|(a, b)| [a as u16, b as u16]);
        Self { pages, ..Self::default() }
    }

    pub fn read(&mut self, data: &[u8], pts: Micros) -> Vec<Page> {
        let mut pages = Vec::new();
        // Matroska leaves these two out.
        let mut rest = data.strip_prefix(&[0x20, 0]).unwrap_or(data);
        while let [0x0f, kind, a, b, c, d, more @ ..] = rest {
            let (page, size) = (u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]) as usize);
            let Some((body, others)) = more.split_at_checked(size) else { break };
            rest = others;
            if self.pages.is_some_and(|p| !p.contains(&page)) {
                continue;
            }
            match kind {
                0x10 => {
                    pages.extend(self.page());
                    self.composition(body, pts);
                }
                0x11 => drop(self.region(body)),
                0x12 => drop(self.table(body)),
                0x13 => drop(self.object(body)),
                0x14 => {
                    let size = |at| word(body, at).map(|v| v as u32 + 1);
                    self.screen = size(1).zip(size(3));
                    let at = |at| word(body, at).filter(|_| body[0] & 8 != 0).map_or(0, |v| v as i32);
                    self.corner = (at(5), at(9));
                }
                0x80 => pages.extend(self.page()),
                _ => {}
            }
        }
        // Many broadcasts do not say that this was all of it.
        pages.extend(self.page());
        pages
    }

    fn composition(&mut self, body: &[u8], pts: Micros) -> Option<()> {
        let &[long, state, ..] = body else { return None };
        // Everything comes anew.
        if state >> 2 & 3 != 0 {
            self.regions.clear();
            self.tables.clear();
        }
        let regions = body[2..].as_chunks::<6>().0.iter();
        let placed = regions.map(|r| (r[0], i32::from(r[2]) << 8 | r[3] as i32, i32::from(r[4]) << 8 | r[5] as i32));
        self.now = Some(Composition { start: pts, long: long as Micros * 1_000_000, placed: placed.collect() });
        Some(())
    }

    fn region(&mut self, body: &[u8]) -> Option<()> {
        let (&[id, how, _, _, _, _, depth, table, whole, parts], mut objects) = body.split_first_chunk()?;
        let size = (word(body, 2)?, word(body, 4)?);
        if !(1..=LARGEST).contains(&size.0) || !(1..=LARGEST).contains(&size.1) {
            return None;
        }
        let depth = match depth >> 2 & 7 {
            1 => 2,
            2 => 4,
            _ => 8,
        };
        let color = match depth {
            2 => parts >> 2 & 3,
            4 => parts >> 4,
            _ => whole,
        };
        let old = self.regions.remove(&id).filter(|r| r.size == size);
        let is_new = old.is_none();
        let mut pixels = old.map_or_else(|| vec![0; size.0 * size.1], |r| r.pixels);
        if is_new || how >> 3 & 1 != 0 {
            pixels.fill(color);
        }
        let mut list = Vec::new();
        while let (Some(id), Some(x), Some(y)) = (word(objects, 0), word(objects, 2), word(objects, 4)) {
            list.push((id as u16, x & 0xfff, y & 0xfff));
            // Those made of letters have two colours more.
            let long = if matches!(x >> 14, 1 | 2) { 8 } else { 6 };
            objects = objects.get(long..).unwrap_or(&[]);
        }
        self.regions.insert(id, Region { size, depth, table, objects: list, pixels });
        Some(())
    }

    fn table(&mut self, body: &[u8]) -> Option<()> {
        let space = colors_for(self.screen.map_or(576, |s| s.1));
        let (&[id, _], mut rest) = body.split_first_chunk()?;
        let tables = self.tables.entry(id).or_insert_with(usual);
        while let &[i, how, ..] = rest {
            let (y, cr, cb, clear, long) = if how & 1 != 0 {
                (*rest.get(2)?, *rest.get(3)?, *rest.get(4)?, *rest.get(5)?, 6)
            } else {
                let v = word(rest, 2)?;
                let (y, cr, cb, t) = (v >> 10, v >> 6 & 15, v >> 2 & 15, v & 3);
                ((y << 2) as u8, (cr << 4) as u8, (cb << 4) as u8, (t * 85) as u8, 4)
            };
            let [r, g, b] = space.rgb(y, cb, cr);
            // No brightness at all: nothing is there.
            let color = [r, g, b, if y == 0 { 0 } else { 255 - clear }];
            for (table, bit) in tables.iter_mut().zip([0x80, 0x40, 0x20]) {
                if how & bit != 0
                    && let Some(c) = table.get_mut(i as usize)
                {
                    *c = color;
                }
            }
            rest = &rest[long..];
        }
        Some(())
    }

    fn object(&mut self, body: &[u8]) -> Option<()> {
        let id = word(body, 0)? as u16;
        // Letters, which nobody sends.
        if *body.get(2)? >> 2 & 3 != 0 {
            return None;
        }
        let (upper, lower) = (word(body, 3)?, word(body, 5)?);
        let data = body.get(7..)?;
        let first = &data[..upper.min(data.len())];
        // The same rows twice, if there are none for every other one.
        let second = if lower == 0 { first } else { data.get(upper..(upper + lower).min(data.len()))? };
        for r in self.regions.values_mut() {
            for (_, x, y) in r.objects.iter().copied().filter(|o| o.0 == id).collect::<Vec<_>>() {
                r.paint(first, x, y);
                r.paint(second, x, y + 1);
            }
        }
        Some(())
    }

    fn page(&mut self) -> Option<Page> {
        let Composition { start, long, placed } = self.now.take()?;
        let image = |(id, x, y): (u8, i32, i32)| {
            let r = self.regions.get(&id)?;
            let i = match r.depth {
                2 => 0,
                4 => 1,
                _ => 2,
            };
            let colors: Arc<[[u8; 4]]> = match self.tables.get(&r.table) {
                Some(t) => t[i][..].into(),
                None => usual()[i][..].into(),
            };
            let map = Bitmap::of(&r.pixels, r.size.0, r.size.1)?.into();
            // Before there was high definition nothing said how large it is.
            Some(Image {
                screen: Some(self.screen.unwrap_or((720, 576))),
                square: false,
                at: (x + self.corner.0, y + self.corner.1),
                map,
                colors,
            })
        };
        Some(Page {
            start,
            long: Some(long).filter(|l| *l > 0),
            images: placed.into_iter().filter_map(image).collect(),
        })
    }
}

impl Region {
    /// Paints every other row, from `y` on.
    fn paint(&mut self, data: &[u8], x: usize, mut y: usize) {
        // How few bits become more, until the file says otherwise.
        let mut two_to_four = [0, 7, 8, 15];
        let mut two_to_eight = [0, 0x77, 0x88, 0xff];
        let mut four_to_eight: [u8; 16] = std::array::from_fn(|i| i as u8 * 0x11);
        let mut b = Bits { data, at: 0 };
        let mut at = x;
        while let Some(kind) = b.get(8) {
            match kind {
                0x10..=0x12 => {
                    let depth = self.depth;
                    let width = self.size.0;
                    let row = self.pixels.get_mut(y * width..(y + 1) * width);
                    let Some(row) = row else { return };
                    let mut put = |long: usize, color: usize| {
                        let color = match (kind, depth) {
                            (0x10, 4) => two_to_four[color & 3],
                            (0x10, 8) => two_to_eight[color & 3],
                            (0x11, 8) => four_to_eight[color & 15],
                            // More bits than there are colours: the upper ones.
                            (0x11, 2) => (color >> 2) as u8,
                            (0x12, 2) => (color >> 6) as u8,
                            (0x12, 4) => (color >> 4) as u8,
                            _ => color as u8,
                        };
                        let end = (at + long).min(width);
                        row[at.min(end)..end].fill(color);
                        at += long;
                    };
                    let read = match kind {
                        0x10 => runs_of_two(&mut b, &mut put),
                        0x11 => runs_of_four(&mut b, &mut put),
                        _ => runs_of_eight(&mut b, &mut put),
                    };
                    if read.is_none() {
                        return;
                    }
                    b.at = b.at.next_multiple_of(8);
                }
                0x20 => two_to_four = std::array::from_fn(|_| b.get(4).unwrap_or(0) as u8),
                0x21 => two_to_eight = std::array::from_fn(|_| b.get(8).unwrap_or(0) as u8),
                0x22 => four_to_eight = std::array::from_fn(|_| b.get(8).unwrap_or(0) as u8),
                0xf0 => (at, y) = (x, y + 2),
                _ => {}
            }
        }
    }
}

/// Runs with two bits per colour, until their end; `None` if that is missing.
fn runs_of_two(b: &mut Bits, put: &mut impl FnMut(usize, usize)) -> Option<()> {
    loop {
        let color = b.get(2)?;
        if color != 0 {
            put(1, color);
        } else if b.get(1)? == 1 {
            put(b.get(3)? + 3, b.get(2)?);
        } else if b.get(1)? == 1 {
            put(1, 0);
        } else {
            match b.get(2)? {
                0 => return Some(()),
                1 => put(2, 0),
                2 => put(b.get(4)? + 12, b.get(2)?),
                _ => put(b.get(8)? + 29, b.get(2)?),
            }
        }
    }
}

fn runs_of_four(b: &mut Bits, put: &mut impl FnMut(usize, usize)) -> Option<()> {
    loop {
        let color = b.get(4)?;
        if color != 0 {
            put(1, color);
        } else if b.get(1)? == 0 {
            match b.get(3)? {
                0 => return Some(()),
                n => put(n + 2, 0),
            }
        } else if b.get(1)? == 0 {
            put(b.get(2)? + 4, b.get(4)?);
        } else {
            match b.get(2)? {
                0 => put(1, 0),
                1 => put(2, 0),
                2 => put(b.get(4)? + 9, b.get(4)?),
                _ => put(b.get(8)? + 25, b.get(4)?),
            }
        }
    }
}

fn runs_of_eight(b: &mut Bits, put: &mut impl FnMut(usize, usize)) -> Option<()> {
    loop {
        let color = b.get(8)?;
        if color != 0 {
            put(1, color);
        } else if b.get(1)? == 0 {
            match b.get(7)? {
                0 => return Some(()),
                n => put(n, 0),
            }
        } else {
            put(b.get(7)?, b.get(8)?);
        }
    }
}

/// The colours for 2, 4 and 8 bits of who does not send any.
fn usual() -> [Vec<[u8; 4]>; 3] {
    let two = vec![[0; 4], [255; 4], [0, 0, 0, 255], [127, 127, 127, 255]];
    let mix = |i: usize, on: u8| [1, 2, 4].map(|bit| if i & bit != 0 { on } else { 0 });
    let opaque = |[r, g, b]: [u8; 3], a: u8| [r, g, b, a];
    let four = (0..16).map(|i| match i {
        0 => [0; 4],
        1..8 => opaque(mix(i, 255), 255),
        _ => opaque(mix(i, 127), 255),
    });
    let eight = (0..256).map(|i| {
        let (weak, strong) = (mix(i, 1), mix(i >> 4, 1));
        let sum = |a: u8, b: u8, more: u8| std::array::from_fn(|c| weak[c] * a + strong[c] * b + more);
        match i {
            0 => [0; 4],
            1..8 => opaque(mix(i, 255), 63),
            _ => match i & 0x88 {
                0 => opaque(sum(85, 170, 0), 255),
                0x08 => opaque(sum(85, 170, 0), 127),
                0x80 => opaque(sum(43, 85, 127), 255),
                _ => opaque(sum(43, 85, 0), 255),
            },
        }
    });
    [two, four.collect(), eight.collect()]
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn segment(kind: u8, body: &[u8]) -> Vec<u8> {
        [&[0x0f, kind, 0, 1], &(body.len() as u16).to_be_bytes()[..], body].concat()
    }

    /// A page with a region of 8 by 2 pixels at `(100, 500)`: colour 1 above,
    /// below it two pixels of 2.
    pub fn page() -> Vec<u8> {
        let mut d = vec![0x20, 0];
        d.extend(segment(0x10, &[5, 0x04, 0, 0, 0, 100, 1, 0xf4]));
        d.extend(segment(0x11, &[0, 0, 0, 8, 0, 2, 2 << 2, 0, 0, 0, 0, 7, 0, 0, 0, 0]));
        d.extend(segment(0x12, &[0, 0, 1, 0x41, 235, 128, 128, 0, 2, 0x41, 81, 240, 90, 127]));
        // Colour 1 eight times is a run of 4 and 4 with 4 bits: 0000 1 0 11 0001.
        let upper = [0x11, 0b0000_1011, 0b0001_0000, 0b1000_0001, 0, 0xf0];
        let lower = [0x11, 0x22, 0, 0xf0];
        let sizes = [0, upper.len() as u8, 0, lower.len() as u8];
        d.extend(segment(0x13, &[&[0, 7, 0], &sizes[..], &upper, &lower].concat()));
        d.extend(segment(0x80, &[]));
        d.push(0xff);
        d
    }

    #[test]
    fn a_page_with_a_region() {
        let pages = Dvb::new(&[0, 1, 0, 1]).read(&page(), 3);
        assert_eq!((pages.len(), pages[0].start, pages[0].long), (1, 3, Some(5_000_000)));
        let image = &pages[0].images[0];
        assert_eq!((image.screen, image.at), (Some((720, 576)), (100, 500)));
        assert_eq!(*image.map, Bitmap::of(&[1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 0, 0, 0, 0, 0, 0], 8, 2).unwrap());
        assert_eq!(image.colors[1], [255; 4]);
        assert_eq!(image.colors[2][3], 128);
        assert!(image.colors[2][0] > 250 && image.colors[2][1] < 5);
        // Another page of the same stream.
        assert!(Dvb::new(&[0, 9, 0, 9]).read(&page(), 3).is_empty());
    }

    #[test]
    fn usual_colours() {
        let [two, four, eight] = usual();
        assert_eq!((two.len(), four.len(), eight.len()), (4, 16, 256));
        assert_eq!((four[1], four[9], eight[0x77]), ([255, 0, 0, 255], [127, 0, 0, 255], [255; 4]));
    }

    #[test]
    fn damage_is_survived() {
        let good = page();
        for n in 0..good.len() {
            Dvb::default().read(&good[..n], 0);
            for value in [0, 1, 5, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[n] = value;
                Dvb::default().read(&bad, 0);
            }
        }
    }
}
