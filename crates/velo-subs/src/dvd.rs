//! Subtitles of DVDs (VobSub): pictures in four colours, each with the times
//! it comes and goes.

use velo_core::Micros;

use crate::image::{Bitmap, Image, Rows};
use crate::pgs::Page;

/// What the disc says about all of its subtitles, which files made from it
/// have as text.
#[derive(Default)]
pub struct Dvd {
    screen: Option<(u32, u32)>,
    /// Red, green and blue; four of them are used at a time.
    colors: Option<[[u8; 3]; 16]>,
}

impl Dvd {
    /// Reads lines as `size: 720x576` and `palette: 000000, ffffff, …`.
    pub fn parse(text: &str) -> Self {
        let mut d = Self::default();
        for (key, value) in text.lines().filter_map(|l| l.split_once(':')) {
            match key.trim() {
                "size" => {
                    let size = value.trim().split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                    d.screen = size.filter(|s| s.0 > 0 && s.1 > 0);
                }
                "palette" => {
                    let of = |v: &str| {
                        u32::from_str_radix(v.trim(), 16).ok().map(|v| [(v >> 16) as u8, (v >> 8) as u8, v as u8])
                    };
                    let colors: Vec<_> = value.split(',').map_while(of).collect();
                    d.colors = colors.try_into().ok();
                }
                _ => {}
            }
        }
        d
    }

    /// Reads one picture with the orders that belong to it.
    pub fn read(&self, data: &[u8], pts: Micros) -> Option<Page> {
        let word = |at: usize| Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize);
        let mut at = word(2)?;
        let (mut from, mut to) = (None, None);
        let (mut colors, mut alphas) = ([0u8; 4], [0u8; 4]);
        let mut area = None;
        let mut fields = None;
        // Groups of orders, each for a time.
        for _ in 0..64 {
            let (when, next) = (word(at)? as Micros * 1024 * 1_000_000 / 90_000, word(at + 2)?);
            let mut i = at + 4;
            while let Some(&order) = data.get(i) {
                i += 1;
                let four = |i: usize| {
                    Some([data.get(i + 1)? & 15, data.get(i + 1)? >> 4, data.get(i)? & 15, data.get(i)? >> 4])
                };
                match order {
                    0 | 1 => from = from.or(Some(when)),
                    2 => to = to.or(Some(when)),
                    3 => {
                        colors = four(i)?;
                        i += 2;
                    }
                    4 => {
                        // It may fade; as it is when it can be seen.
                        let new = four(i)?;
                        if new.iter().any(|a| *a > 0) && alphas == [0; 4] {
                            alphas = new;
                        }
                        i += 2;
                    }
                    5 => {
                        let b = data.get(i..i + 6)?;
                        let pair = |b: &[u8]| {
                            ((b[0] as usize) << 4 | b[1] as usize >> 4, (b[1] as usize & 15) << 8 | b[2] as usize)
                        };
                        area = Some((pair(&b[..3]), pair(&b[3..])));
                        i += 6;
                    }
                    6 => {
                        fields = Some([word(i)?, word(i + 2)?]);
                        i += 4;
                    }
                    // Other colours for parts of it: only for menus.
                    7 => i += word(i)?.max(2),
                    _ => break,
                }
            }
            if next <= at {
                break;
            }
            at = next;
        }
        let ((x0, x1), (y0, y1)) = area?;
        let map = unpack(data, fields?, (x1.checked_sub(x0)? + 1, y1.checked_sub(y0)? + 1))?;
        let start = from.unwrap_or(0);
        Some(Page {
            start: pts + start,
            long: to.map(|t| t - start).filter(|t| *t > 0),
            images: vec![Image {
                screen: self.screen,
                square: false,
                at: (x0 as i32, y0 as i32),
                colors: self.look(colors, alphas, &map).into(),
                map: map.into(),
            }],
        })
    }

    /// The four colours of a picture.
    fn look(&self, colors: [u8; 4], alphas: [u8; 4], map: &Bitmap) -> [[u8; 4]; 4] {
        let rgb = match &self.colors {
            Some(all) => colors.map(|c| all[c as usize]),
            None => guess(colors, alphas, map),
        };
        std::array::from_fn(|i| [rgb[i][0], rgb[i][1], rgb[i][2], alphas[i] * 17])
    }
}

/// Greys for colours that are not known: letters are white and what is around
/// them is black. That is what meets the empty part of the picture most often.
fn guess(colors: [u8; 4], alphas: [u8; 4], map: &Bitmap) -> [[u8; 3]; 4] {
    // For each colour of the disc: pixels, and how often it meets nothing.
    let mut seen = [(0usize, 0usize); 16];
    for (_, row) in map.rows() {
        let mut before = None;
        for r in row {
            let i = r.color as usize & 3;
            let now = (alphas[i] > 0).then_some(colors[i] as usize);
            if let Some(c) = now {
                seen[c].0 += r.long as usize;
            }
            if let (Some(c), None) | (None, Some(c)) = (before.flatten(), now) {
                seen[c].1 += 1;
            }
            before = Some(now);
        }
    }
    let mut used: Vec<usize> = (0..16).filter(|&c| seen[c].0 > 0).collect();
    used.sort_by(|&a, &b| (seen[b].1 * seen[a].0).cmp(&(seen[a].1 * seen[b].0)));
    let last = used.len().saturating_sub(1);
    colors.map(|c| match used.iter().position(|u| *u == c as usize) {
        Some(i) if last > 0 => [(255 * i / last) as u8; 3],
        _ => [255; 3],
    })
}

/// Every other row comes from the second half of the data.
fn unpack(data: &[u8], fields: [usize; 2], (width, height): (usize, usize)) -> Option<Bitmap> {
    let mut rows = Rows::new(width, height)?;
    let mut at = fields.map(|f| f * 2);
    for y in 0..height {
        let at = &mut at[y % 2];
        let mut half = || {
            let b = data.get(*at / 2).map_or(0, |b| if *at % 2 == 0 { b >> 4 } else { b & 15 });
            *at += 1;
            b as usize
        };
        let mut left = width;
        while left > 0 {
            // Longer runs take more bits, which is seen by zeros at the start.
            let mut v = half();
            for enough in [0x4, 0x10, 0x40] {
                if v >= enough {
                    break;
                }
                v = v << 4 | half();
            }
            let long = if v < 4 { left } else { (v >> 2).min(left) };
            rows.push(long, (v & 3) as u8);
            left -= long;
        }
        rows.end_row();
        *at += *at % 2;
    }
    Some(rows.finish())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A picture of 8 by 2 pixels at `(16, 32)`, on from 0.1 to 2.1 seconds:
    /// a row of colour 1, then two of 2 and the rest empty.
    pub fn picture() -> Vec<u8> {
        let mut d = vec![0, 0, 0, 0];
        d.extend([0x21, 0x00]);
        d.extend([0xa0, 0x00]);
        let orders = d.len();
        d[3] = orders as u8;
        d.extend([0, 9, 0, 0]);
        d.extend([3, 0x32, 0x10, 4, 0x0f, 0xf0, 5, 0x01, 0x00, 0x17, 0x02, 0x00, 0x21, 6, 0, 4, 0, 6, 1, 0xff]);
        let end = d.len();
        d[orders + 3] = end as u8;
        d.extend([0, 185, 0, end as u8, 2, 0xff]);
        d[1] = d.len() as u8;
        d
    }

    #[test]
    fn a_picture_and_its_times() {
        let dvd = Dvd::parse(
            "# text\nsize: 720x576\npalette: 000000, ff0000, 00ff00, 0000ff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0\n",
        );
        let page = dvd.read(&picture(), 1_000_000).unwrap();
        assert_eq!((page.start, page.long), (1_102_400, Some(2_002_488)));
        let image = &page.images[0];
        assert_eq!((image.screen, image.at), (Some((720, 576)), (16, 32)));
        assert_eq!(*image.map, Bitmap::of(&[1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 0, 0, 0, 0, 0, 0], 8, 2).unwrap());
        assert_eq!(image.colors[..], [[0, 0, 0, 0], [255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 0]]);
    }

    #[test]
    fn colours_that_are_not_known() {
        let page = Dvd::parse("").read(&picture(), 0).unwrap();
        assert_eq!(page.images[0].screen, None);
        // An outline of 3 around letters of 1, whichever comes first.
        let map = Bitmap::of(&[0, 3, 3, 3, 0, 0, 3, 1, 3, 0, 0, 3, 1, 3, 0, 0, 3, 3, 3, 0], 5, 4).unwrap();
        let (black, white) = ([0; 3], [255; 3]);
        assert_eq!(guess([0, 5, 6, 7], [0, 15, 15, 15], &map), [white, white, white, black]);
        // Only one colour.
        assert_eq!(guess([0, 5, 6, 5], [0, 15, 15, 15], &map), [white; 4]);
    }

    #[test]
    fn damage_is_survived() {
        let good = picture();
        let dvd = Dvd::default();
        for n in 0..good.len() {
            dvd.read(&good[..n], 0);
            for value in [0, 1, 5, 0x7f, 0xff] {
                let mut bad = good.clone();
                bad[n] = value;
                dvd.read(&bad, 0);
            }
        }
    }
}
