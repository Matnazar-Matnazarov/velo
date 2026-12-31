//! What the numbers in a picture stand for, and how to show high dynamic range
//! and wide gamut on an ordinary screen.
//!
//! Files describe their colours with the code points of ITU-T H.273, often only
//! in part and sometimes in two places. [`Codes`] is what a file says,
//! [`Color`] what is made of it.

#![allow(clippy::excessive_precision)] // Constants as the standards print them.

use std::sync::OnceLock;

/// How Y, Cb and Cr are made of red, green and blue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpace {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
}

impl ColorSpace {
    /// The share of red and of blue in the brightness.
    pub fn weights(self) -> (f32, f32) {
        match self {
            Self::Bt601 => (0.299, 0.114),
            Self::Bt709 => (0.2126, 0.0722),
            Self::Bt2020 => (0.2627, 0.0593),
        }
    }

    /// Red, green and blue of a colour as video has it, in limited range.
    pub fn rgb(self, y: u8, cb: u8, cr: u8) -> [u8; 3] {
        let (kr, kb) = self.weights();
        let y = (y as f32 - 16.0) / 219.0;
        let (cb, cr) = ((cb as f32 - 128.0) / 112.0, (cr as f32 - 128.0) / 112.0);
        let (r, b) = (y + (1.0 - kr) * cr, y + (1.0 - kb) * cb);
        let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
        [r, g, b].map(|v| (v * 255.0 + 0.5).clamp(0.0, 255.0) as u8)
    }
}

/// How values stand for light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transfer {
    /// Relative to the white of the screen, as video has always been.
    #[default]
    Sdr,
    /// HDR10 and Dolby Vision: absolute, up to 10 000 cd/m² (SMPTE ST 2084).
    Pq,
    /// HDR broadcasts and phones: relative, with room above white (ARIB B67).
    Hlg,
}

/// Colour description as written in files. 2 means "not said".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Codes {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: Option<bool>,
}

impl Default for Codes {
    fn default() -> Self {
        Self { primaries: Self::UNSAID, transfer: Self::UNSAID, matrix: Self::UNSAID, full_range: None }
    }
}

impl Codes {
    const UNSAID: u8 = 2;

    /// These, completed by `other` where they say nothing.
    pub fn or(self, other: Codes) -> Codes {
        let pick = |a: u8, b: u8| if a == Self::UNSAID { b } else { a };
        Codes {
            primaries: pick(self.primaries, other.primaries),
            transfer: pick(self.transfer, other.transfer),
            matrix: pick(self.matrix, other.matrix),
            full_range: self.full_range.or(other.full_range),
        }
    }

    /// What they mean for a picture `height` pixels high. High definition came
    /// with BT.709, so the height tells what a silent file most likely has.
    pub fn resolve(self, height: u32) -> Color {
        let transfer = match self.transfer {
            16 => Transfer::Pq,
            18 => Transfer::Hlg,
            _ => Transfer::Sdr,
        };
        let wide = match self.primaries {
            9 => true,
            // There is no HDR video with the old, narrow colours.
            Self::UNSAID => transfer != Transfer::Sdr || matches!(self.matrix, 9 | 10),
            _ => false,
        };
        let matrix = match self.matrix {
            1 => ColorSpace::Bt709,
            4..=6 => ColorSpace::Bt601,
            9 | 10 => ColorSpace::Bt2020,
            _ if wide => ColorSpace::Bt2020,
            _ if height >= 720 => ColorSpace::Bt709,
            _ => ColorSpace::Bt601,
        };
        Color { matrix, full_range: self.full_range.unwrap_or(false), transfer, wide }
    }
}

/// How to turn a decoded picture into what is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Color {
    pub matrix: ColorSpace,
    /// Black is 0 and white 255, not 16 and 235.
    pub full_range: bool,
    pub transfer: Transfer,
    /// Red, green and blue are those of BT.2020, purer than a screen has.
    pub wide: bool,
}

impl Color {
    pub fn is_hdr(self) -> bool {
        self.transfer != Transfer::Sdr
    }

    /// The table that brings these colours to an ordinary screen; `None` when
    /// they are made for one already.
    pub fn cube(self) -> Option<&'static Cube> {
        static CUBES: [OnceLock<Cube>; 5] = [const { OnceLock::new() }; 5];
        let i = match (self.transfer, self.wide) {
            (Transfer::Sdr, false) => return None,
            (Transfer::Sdr, true) => 0,
            (Transfer::Pq, wide) => 1 + wide as usize,
            (Transfer::Hlg, wide) => 3 + wide as usize,
        };
        Some(CUBES[i].get_or_init(|| Cube::new(self.transfer, self.wide)))
    }
}

/// Light of the white of a page on an ordinary screen, in cd/m² (ITU-R BT.2408).
const WHITE: f32 = 203.0;
/// Films are graded for highlights up to here; brighter ones are rare.
const PEAK: f32 = 1000.0;
/// What screens make of their input.
const GAMMA: f32 = 2.2;

/// PQ value (0..1) to light in cd/m².
fn pq_to_light(v: f32) -> f32 {
    let p = v.clamp(0.0, 1.0).powf(1.0 / 78.84375);
    10_000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
}

fn light_to_pq(light: f32) -> f32 {
    let y = (light / 10_000.0).clamp(0.0, 1.0).powf(0.1593017578125);
    ((0.8359375 + 18.8515625 * y) / (1.0 + 18.6875 * y)).powf(78.84375)
}

/// HLG value (0..1) to the light of the scene, 0..1.
fn hlg_to_scene(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.5 { v * v / 3.0 } else { (((v - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0 }
}

/// Light an ordinary screen shows for `light`, both in cd/m²: the same up to
/// about half of its white, then ever less more, so that highlights keep their
/// shape (the curve of ITU-R BT.2390).
fn squeeze(light: f32) -> f32 {
    let top = light_to_pq(PEAK);
    let x = (light_to_pq(light) / top).min(1.0);
    let max = light_to_pq(WHITE) / top;
    let knee = 1.5 * max - 0.5;
    if x <= knee {
        return light;
    }
    let t = (x - knee) / (1.0 - knee);
    let (t2, t3) = (t * t, t * t * t);
    let y = (2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (3.0 * t2 - 2.0 * t3) * max;
    pq_to_light(y * top)
}

/// Linear BT.2020 to linear BT.709.
fn narrow([r, g, b]: [f32; 3]) -> [f32; 3] {
    [
        1.660_491 * r - 0.587_641_1 * g - 0.072_849_9 * b,
        -0.124_550_5 * r + 1.132_899_9 * g - 0.008_349_4 * b,
        -0.018_150_8 * r - 0.100_578_9 * g + 1.118_729_7 * b,
    ]
}

/// Brings a colour the screen does not have to the nearest one of the same
/// hue and brightness, by mixing in grey.
fn fit(c: [f32; 3]) -> [f32; 3] {
    let grey = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).clamp(0.0, 1.0);
    let keep = c.iter().fold(1.0f32, |keep, &v| {
        let room = if v < 0.0 { grey / (grey - v) } else if v > 1.0 { (1.0 - grey) / (v - grey) } else { 1.0 };
        keep.min(room)
    });
    c.map(|v| (grey + (v - grey) * keep).clamp(0.0, 1.0))
}

/// A table from the red, green and blue in the file to those of the screen.
/// Values between its points are mixed from four of the eight around them, the
/// two nearest greys always among them: with all eight, as graphics cards do it
/// by themselves, dark greys get a tint. The cost is the same whatever the
/// curves behind it.
pub struct Cube {
    /// Red changes fastest, then green.
    points: Vec<[f32; 3]>,
}

impl Cube {
    /// Points along each side.
    pub const SIDE: usize = 33;

    fn new(transfer: Transfer, wide: bool) -> Self {
        const N: usize = Cube::SIDE;
        // One dimension at a time as far as possible: 33 points and not 36 000.
        let values: [f32; N] = std::array::from_fn(|i| i as f32 / (N - 1) as f32);
        let light = values.map(|v| match transfer {
            Transfer::Sdr => v.powf(GAMMA) * WHITE,
            Transfer::Pq => pq_to_light(v),
            Transfer::Hlg => hlg_to_scene(v),
        });
        let mut points = Vec::with_capacity(N * N * N);
        for &b in &light {
            for &g in &light {
                for &r in &light {
                    let mut c = [r, g, b];
                    if transfer == Transfer::Hlg {
                        // The light of the screen depends on that of the scene.
                        let y = 0.2627 * r + 0.678 * g + 0.0593 * b;
                        c = c.map(|v| v * PEAK * y.powf(0.2));
                    }
                    if transfer != Transfer::Sdr {
                        // All three alike, so that hues stay what they are.
                        let most = c[0].max(c[1]).max(c[2]);
                        let k = if most > 0.0 { squeeze(most) / most } else { 0.0 };
                        c = c.map(|v| v * k);
                    }
                    let c = c.map(|v| v / WHITE);
                    let c = fit(if wide { narrow(c) } else { c });
                    points.push(c.map(|v| v.powf(1.0 / GAMMA)));
                }
            }
        }
        Self { points }
    }

    pub fn points(&self) -> &[[f32; 3]] {
        &self.points
    }

    /// The colour for `c`, all 0..1. The renderer has the same in its shader.
    pub fn at(&self, c: [f32; 3]) -> [f32; 3] {
        const N: usize = Cube::SIDE;
        const STEPS: [usize; 3] = [1, N, N * N];
        let mut at = 0;
        let mut rest = [(0.0, 0); 3];
        for (i, v) in c.into_iter().enumerate() {
            let x = v.clamp(0.0, 1.0) * (N - 1) as f32;
            let low = (x as usize).min(N - 2);
            at += low * STEPS[i];
            rest[i] = (x - low as f32, STEPS[i]);
        }
        // From the darkest corner to the brightest, the longest way first.
        rest.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut out = self.points[at].map(|v| v * (1.0 - rest[0].0));
        for (i, &(t, step)) in rest.iter().enumerate() {
            at += step;
            let share = t - rest.get(i + 1).map_or(0.0, |r| r.0);
            for (o, p) in out.iter_mut().zip(self.points[at]) {
                *o += p * share;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(primaries: u8, transfer: u8, matrix: u8) -> Color {
        Codes { primaries, transfer, matrix, full_range: None }.resolve(1080)
    }

    #[test]
    fn colours_of_video() {
        assert_eq!(ColorSpace::Bt709.rgb(16, 128, 128), [0, 0, 0]);
        assert_eq!(ColorSpace::Bt601.rgb(235, 128, 128), [255, 255, 255]);
        let is_red = |c: [u8; 3]| c.iter().zip([255, 0, 0]).all(|(a, b)| a.abs_diff(b) <= 2);
        assert!(is_red(ColorSpace::Bt709.rgb(63, 102, 240)) && is_red(ColorSpace::Bt601.rgb(81, 90, 240)));
    }

    #[test]
    fn silent_files_are_guessed_by_height() {
        assert_eq!(Codes::default().resolve(1080).matrix, ColorSpace::Bt709);
        assert_eq!(Codes::default().resolve(576).matrix, ColorSpace::Bt601);
        assert_eq!(Codes::default().resolve(1080).cube().map(|_| ()), None);
    }

    #[test]
    fn what_is_said_counts() {
        // A small video in the colours of high definition, and the reverse.
        assert_eq!(Codes { matrix: 1, ..Codes::default() }.resolve(360).matrix, ColorSpace::Bt709);
        assert_eq!(Codes { matrix: 6, ..Codes::default() }.resolve(1080).matrix, ColorSpace::Bt601);
        let hdr = color(9, 16, 9);
        assert_eq!((hdr.matrix, hdr.transfer, hdr.wide), (ColorSpace::Bt2020, Transfer::Pq, true));
        // Only the transfer is given: the rest follows.
        assert_eq!(color(2, 18, 2), Color { transfer: Transfer::Hlg, ..color(9, 1, 9) });
    }

    #[test]
    fn the_first_description_wins_and_the_second_completes() {
        let stream = Codes { matrix: 1, ..Codes::default() };
        let file = Codes { primaries: 9, transfer: 16, matrix: 9, full_range: Some(true) };
        assert_eq!(stream.or(file), Codes { matrix: 1, ..file });
        assert_eq!(Codes::default().or(file), file);
    }

    #[test]
    fn light_and_pq_undo_each_other() {
        // Reference points of BT.2408.
        assert!((light_to_pq(203.0) - 0.58).abs() < 0.002);
        assert!((light_to_pq(1000.0) - 0.752).abs() < 0.002);
        for light in [0.1, 1.0, 50.0, 203.0, 4000.0] {
            assert!((pq_to_light(light_to_pq(light)) / light - 1.0).abs() < 0.01, "{light}");
        }
    }

    #[test]
    fn highlights_are_bent_not_cut() {
        assert_eq!(squeeze(50.0), 50.0);
        assert!((squeeze(PEAK) - WHITE).abs() < 1.0);
        let mut last = 0.0;
        for i in 0..=100 {
            let y = squeeze(i as f32 * 10.0);
            assert!(y >= last && y <= WHITE * 1.005, "{i}: {y} after {last}");
            last = y;
        }
    }

    #[test]
    fn grey_stays_grey_and_black_stays_black() {
        for c in [color(9, 16, 9), color(9, 18, 9), color(9, 1, 9)] {
            let cube = c.cube().unwrap();
            assert!(cube.at([0.0; 3]).iter().all(|&v| v < 0.004), "{c:?}");
            let mut last = 0.0;
            for i in 0..=50 {
                let [r, g, b] = cube.at([i as f32 / 50.0; 3]);
                assert!((r - g).abs() < 0.001 && (b - g).abs() < 0.001, "{c:?} {i}: {r} {g} {b}");
                assert!(g >= last - 1e-4, "{c:?} {i}");
                last = g;
            }
            assert!(last > 0.98, "{c:?}: white is {last}");
        }
    }

    /// Between its points the table is as good as the real thing.
    #[test]
    fn the_table_is_fine_enough() {
        let cube = color(9, 16, 9).cube().unwrap();
        for i in 0..200 {
            let v = i as f32 / 200.0 * 0.75;
            let want = (squeeze(pq_to_light(v)) / WHITE).powf(1.0 / GAMMA);
            let got = cube.at([v; 3])[1];
            assert!((got - want).abs() < 0.003, "{v}: {got} instead of {want}");
        }
    }

    #[test]
    fn colours_beyond_the_screen_keep_their_hue() {
        // Pure BT.2020 green is outside of BT.709: green stays on top.
        let [r, g, b] = color(9, 1, 9).cube().unwrap().at([0.0, 0.8, 0.0]);
        assert!(g > 0.6 && r < g && b < g, "{r} {g} {b}");
        // Colours both have come out nearly the same.
        let [r, g, b] = color(9, 1, 9).cube().unwrap().at([0.5, 0.45, 0.4]);
        assert!((r - 0.51).abs() < 0.03 && (g - 0.45).abs() < 0.02 && (b - 0.39).abs() < 0.03, "{r} {g} {b}");
    }
}
