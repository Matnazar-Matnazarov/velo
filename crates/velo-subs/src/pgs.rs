//! Subtitles of Blu-rays (PGS). The file says what is on the screen from a
//! time on, until it says something else.

use std::collections::HashMap;
use std::sync::Arc;

use velo_core::Micros;

use crate::image::{Bitmap, Image, Rows, colors_for};

/// What is on the screen from `start` on: nothing, if there are no images.
#[derive(Debug)]
pub struct Page {
    pub start: Micros,
    /// How long, if the file says.
    pub long: Option<Micros>,
    pub images: Vec<Image>,
}

/// Where an object goes on the screen, and the part of it that is shown.
struct Placed {
    object: u16,
    at: (i32, i32),
    part: Option<[usize; 4]>,
}

struct Composition {
    start: Micros,
    screen: (u32, u32),
    palette: u8,
    placed: Vec<Placed>,
}

/// An object that comes in several pieces.
struct Coming {
    id: u16,
    size: (usize, usize),
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Pgs {
    palettes: HashMap<u8, Arc<[[u8; 4]]>>,
    objects: HashMap<u16, Arc<Bitmap>>,
    coming: Option<Coming>,
    now: Option<Composition>,
}

/// Reads the fields of a segment one after the other.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }

    fn byte(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn word(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
}

impl Pgs {
    /// Reads the segments of a packet: a whole page, as in Matroska, or a part
    /// of one, as on the disc.
    pub fn read(&mut self, data: &[u8], pts: Micros) -> Vec<Page> {
        let mut pages = Vec::new();
        let mut f = Fields(data);
        while let (Some(kind), Some(size)) = (f.byte(), f.word()) {
            // One that was cut off is of no use.
            let Some(body) = f.take(size as usize) else { break };
            match kind {
                0x14 => drop(self.palette(body)),
                0x15 => drop(self.object(body)),
                0x16 => {
                    // The end of the page before is missing.
                    pages.extend(self.page());
                    self.composition(body, pts);
                }
                0x80 => pages.extend(self.page()),
                // Windows; the pictures say themselves where they are.
                _ => {}
            }
        }
        pages
    }

    fn composition(&mut self, body: &[u8], start: Micros) -> Option<()> {
        let mut f = Fields(body);
        let screen = (f.word()? as u32, f.word()? as u32);
        let _rate_and_number = f.take(3)?;
        // From here on nothing before is needed.
        if f.byte()? & 0xc0 != 0 {
            *self = Self::default();
        }
        let _only_palette = f.byte()?;
        let palette = f.byte()?;
        let count = f.byte()?;
        let mut placed = Vec::new();
        for _ in 0..count {
            let object = f.word()?;
            let _window = f.byte()?;
            let is_cut = f.byte()? & 0x80 != 0;
            let at = (f.word()? as i32, f.word()? as i32);
            let part = if is_cut {
                Some([f.word()? as usize, f.word()? as usize, f.word()? as usize, f.word()? as usize])
            } else {
                None
            };
            placed.push(Placed { object, at, part });
        }
        self.now = Some(Composition { start, screen, palette, placed });
        Some(())
    }

    fn palette(&mut self, body: &[u8]) -> Option<()> {
        let space = colors_for(self.now.as_ref().map_or(1080, |n| n.screen.1));
        let (&[id, _version], entries) = body.split_first_chunk()?;
        let old = self.palettes.get(&id);
        let mut colors = old.map_or_else(|| vec![[0; 4]; 256], |c| c.to_vec());
        for &[i, y, cr, cb, alpha] in entries.as_chunks().0 {
            let [r, g, b] = space.rgb(y, cb, cr);
            colors[i as usize] = [r, g, b, alpha];
        }
        self.palettes.insert(id, colors.into());
        Some(())
    }

    fn object(&mut self, body: &[u8]) -> Option<()> {
        let mut f = Fields(body);
        let id = f.word()?;
        let _version = f.byte()?;
        let place = f.byte()?;
        if place & 0x80 != 0 {
            let _length = f.take(3)?;
            let size = (f.word()? as usize, f.word()? as usize);
            self.coming = Some(Coming { id, size, data: Vec::new() });
        }
        let c = self.coming.as_mut().filter(|c| c.id == id)?;
        c.data.extend_from_slice(f.0);
        if place & 0x40 != 0 {
            let c = self.coming.take()?;
            self.objects.insert(id, unpack(&c.data, c.size)?.into());
        }
        Some(())
    }

    fn page(&mut self) -> Option<Page> {
        let now = self.now.take()?;
        let image = |p: &Placed| {
            let map = self.objects.get(&p.object)?;
            let map = match p.part {
                Some([x, y, w, h]) => map.part((x, y), (w, h))?.into(),
                None => map.clone(),
            };
            let colors = self.palettes.get(&now.palette)?.clone();
            Some(Image { screen: Some(now.screen), square: true, at: p.at, map, colors })
        };
        Some(Page { start: now.start, long: None, images: now.placed.iter().filter_map(image).collect() })
    }
}

fn unpack(data: &[u8], (width, height): (usize, usize)) -> Option<Bitmap> {
    let mut rows = Rows::new(width, height)?;
    let mut f = Fields(data);
    while !rows.is_full()
        && let Some(b) = f.byte()
    {
        if b != 0 {
            rows.push(1, b);
            continue;
        }
        let Some(b) = f.byte() else { break };
        if b == 0 {
            rows.end_row();
            continue;
        }
        let mut long = (b & 0x3f) as usize;
        if b & 0x40 != 0 {
            long = long << 8 | f.byte().unwrap_or(0) as usize;
        }
        let color = if b & 0x80 != 0 { f.byte().unwrap_or(0) } else { 0 };
        rows.push(long, color);
    }
    Some(rows.finish())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn segment(kind: u8, body: &[u8]) -> Vec<u8> {
        [&[kind], &(body.len() as u16).to_be_bytes()[..], body].concat()
    }

    /// A page with a white block of 8 by 4 pixels at `(100, 900)`; without it
    /// one that clears the screen.
    pub fn page(shows: bool) -> Vec<u8> {
        let mut composition = vec![0x07, 0x80, 0x04, 0x38, 0x10, 0, 1, 0x80, 0, 0, shows as u8];
        if shows {
            composition.extend([0, 5, 0, 0, 0, 100, 0x03, 0x84]);
        }
        let mut out = segment(0x16, &composition);
        if shows {
            out.extend(segment(0x14, &[0, 0, 1, 235, 128, 128, 255]));
            let rows = [0, 0x88, 1, 0, 0].repeat(4);
            // In two pieces.
            out.extend(segment(0x15, &[&[0, 5, 0, 0x80, 0, 0, 24, 0, 8, 0, 4], &rows[..7]].concat()));
            out.extend(segment(0x15, &[&[0, 5, 0, 0x40], &rows[7..]].concat()));
        }
        out.extend(segment(0x80, &[]));
        out
    }

    #[test]
    fn a_page_and_its_end() {
        let mut p = Pgs::default();
        let pages = p.read(&page(true), 7);
        assert_eq!((pages.len(), pages[0].start, pages[0].images.len()), (1, 7, 1));
        let image = &pages[0].images[0];
        assert_eq!((image.screen, image.at), (Some((1920, 1080)), (100, 900)));
        assert_eq!(*image.map, Bitmap::of(&[1; 32], 8, 4).unwrap());
        assert_eq!(image.colors[1], [255; 4]);
        let pages = p.read(&page(false), 9);
        assert_eq!((pages[0].start, pages[0].images.len()), (9, 0));
    }

    #[test]
    fn segments_that_come_one_by_one() {
        let mut p = Pgs::default();
        let whole = page(true);
        let mut rest = &whole[..];
        let mut pages = Vec::new();
        while !rest.is_empty() {
            let size = 3 + u16::from_be_bytes([rest[1], rest[2]]) as usize;
            pages.extend(p.read(&rest[..size], 4));
            rest = &rest[size..];
        }
        assert_eq!((pages.len(), pages[0].images.len()), (1, 1));
        // Another palette for the same picture, as when it fades.
        let mut again = vec![0x07, 0x80, 0x04, 0x38, 0x10, 0, 2, 0, 0x80, 0, 1, 0, 5, 0, 0x80, 0, 100, 3, 0x84];
        again.extend([0, 2, 0, 1, 0, 3, 0, 2]);
        let next = [segment(0x16, &again), segment(0x14, &[0, 1, 1, 235, 128, 128, 9]), segment(0x80, &[])].concat();
        let pages = p.read(&next, 5);
        assert_eq!(pages[0].images[0].colors[1][3], 9);
        // And only a part of it.
        assert_eq!(*pages[0].images[0].map, Bitmap::of(&[1; 6], 3, 2).unwrap());
    }

    #[test]
    fn damage_is_survived() {
        let good = page(true);
        let mut p = Pgs::default();
        for n in 0..good.len() {
            p.read(&good[..n], 0);
            for value in [0, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[n] = value;
                p.read(&bad, 0);
            }
        }
        assert_eq!(p.read(&good, 0).last().unwrap().images.len(), 1);
    }
}
