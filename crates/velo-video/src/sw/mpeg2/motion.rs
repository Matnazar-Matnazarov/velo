//! Prediction: takes blocks from pictures decoded before, half samples
//! between two included.

/// A picture in memory, whole macroblocks in size.
#[derive(Default)]
pub struct Frame {
    pub planes: [Vec<u8>; 3],
    pub strides: [usize; 3],
    /// Lines of each plane.
    pub lines: [usize; 3],
}

impl Frame {
    /// Whether it is as large as one for pictures of this size.
    pub fn fits(&self, width: usize, height: usize) -> bool {
        (self.strides[0], self.lines[0]) == (width.next_multiple_of(16), height.next_multiple_of(32))
    }

    pub fn new(width: usize, height: usize) -> Self {
        // Pictures of fields need whole macroblocks as well.
        let (w, h) = (width.next_multiple_of(16), height.next_multiple_of(32));
        // Black, should nothing ever be drawn into it.
        Self {
            planes: [vec![16; w * h], vec![128; w * h / 4], vec![128; w * h / 4]],
            strides: [w, w / 2, w / 2],
            lines: [h, h / 2, h / 2],
        }
    }
}

/// Every line of a picture, or every other one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lines {
    All,
    Top,
    Bottom,
}

impl Lines {
    pub fn field(bottom: bool) -> Self {
        if bottom { Self::Bottom } else { Self::Top }
    }

    /// The first line, and how far it is to the next.
    #[inline(always)]
    pub fn walk(self) -> (usize, usize) {
        match self {
            Self::All => (0, 1),
            Self::Top => (0, 2),
            Self::Bottom => (1, 2),
        }
    }
}

/// A macroblock being put together: 16x16 samples of brightness and 8x8 of
/// both colours.
#[repr(align(16))]
pub struct Macroblock {
    pub y: [u8; 256],
    pub c: [[u8; 64]; 2],
}

/// Where a prediction goes in a macroblock.
#[derive(Clone, Copy)]
pub struct Place {
    /// First line and the distance to the next.
    pub first: usize,
    pub step: usize,
    /// How many lines, 16 or 8.
    pub count: usize,
}

pub type Vector = [i32; 2];

impl Macroblock {
    /// Fills `place` with what is `by` half samples away from (`x`, `y`) in
    /// `lines` of `from`; with `mix`, with the mean of that and what is there.
    pub fn predict(&mut self, place: Place, from: &Frame, lines: Lines, (x, y): (usize, usize), by: Vector, mix: bool) {
        let Place { first, step, count } = place;
        let s = Source::new(from, 0, lines, (x, y), by, (16, count));
        s.copy::<16>(&mut self.y[first * 16..], step * 16, count, mix);
        // Half as many samples, so half as far, towards none.
        let by = by.map(|v| v / 2);
        for (i, c) in self.c.iter_mut().enumerate() {
            let s = Source::new(from, i + 1, lines, (x / 2, y / 2), by, (8, count / 2));
            // Halves of a macroblock one above the other are so in the colours.
            let first = if step == 1 { first / 2 } else { first };
            s.copy::<8>(&mut c[first * 8..], step * 8, count / 2, mix);
        }
    }
}

/// Where to read from, and which half samples are wanted.
struct Source<'a> {
    from: &'a [u8],
    step: usize,
    half: (bool, bool),
}

impl<'a> Source<'a> {
    #[inline(always)]
    fn new(f: &'a Frame, plane: usize, lines: Lines, at: (usize, usize), by: Vector, (w, h): (usize, usize)) -> Self {
        let (first, every) = lines.walk();
        let stride = f.strides[plane];
        let half = (by[0] & 1 != 0, by[1] & 1 != 0);
        // Vectors that leave the picture are not allowed; damaged streams have
        // them all the same.
        let most = (stride - w - half.0 as usize, (f.lines[plane] / every).saturating_sub(h + half.1 as usize));
        let x = (at.0 as i32 + (by[0] >> 1)).clamp(0, most.0 as i32) as usize;
        let y = (at.1 as i32 + (by[1] >> 1)).clamp(0, most.1 as i32) as usize;
        Self { from: &f.planes[plane][(y * every + first) * stride + x..], step: stride * every, half }
    }

    #[inline(always)]
    fn copy<const W: usize>(&self, to: &mut [u8], to_step: usize, count: usize, mix: bool) {
        // One loop for each case, so that each can work on many samples at once.
        match (self.half, mix) {
            ((false, false), false) => self.lines::<W>(to, to_step, count, |a, _, _, _, _| a),
            ((true, false), false) => self.lines::<W>(to, to_step, count, |a, b, _, _, _| mean(a, b)),
            ((false, true), false) => self.lines::<W>(to, to_step, count, |a, _, c, _, _| mean(a, c)),
            ((true, true), false) => self.lines::<W>(to, to_step, count, |a, b, c, d, _| mean4(a, b, c, d)),
            ((false, false), true) => self.lines::<W>(to, to_step, count, |a, _, _, _, t| mean(t, a)),
            ((true, false), true) => self.lines::<W>(to, to_step, count, |a, b, _, _, t| mean(t, mean(a, b))),
            ((false, true), true) => self.lines::<W>(to, to_step, count, |a, _, c, _, t| mean(t, mean(a, c))),
            ((true, true), true) => self.lines::<W>(to, to_step, count, |a, b, c, d, t| mean(t, mean4(a, b, c, d))),
        }
    }

    /// Calls `f` with each sample, the one right of it, those two one line
    /// further down, and what is there already.
    #[inline(always)]
    fn lines<const W: usize>(
        &self,
        to: &mut [u8],
        to_step: usize,
        count: usize,
        f: impl Fn(u8, u8, u8, u8, u8) -> u8,
    ) {
        let (right, down) = (self.half.0 as usize, if self.half.1 { self.step } else { 0 });
        for i in 0..count {
            let line = &self.from[i * self.step..];
            // Without a half sample that way these are the same samples again.
            let (a, b) = (chunk::<W>(line), chunk::<W>(&line[right..]));
            let (c, d) = (chunk::<W>(&line[down..]), chunk::<W>(&line[down + right..]));
            let Some(t) = to.get_mut(i * to_step..).and_then(|t| t.first_chunk_mut::<W>()) else { return };
            // A plain loop works on many samples at once, `array::from_fn` not.
            for x in 0..W {
                t[x] = f(a[x], b[x], c[x], d[x], t[x]);
            }
        }
    }
}

#[inline(always)]
fn chunk<const W: usize>(b: &[u8]) -> &[u8; W] {
    b.first_chunk().expect("inside the picture")
}

#[inline(always)]
fn mean(a: u8, b: u8) -> u8 {
    ((a as u16 + b as u16 + 1) >> 1) as u8
}

#[inline(always)]
fn mean4(a: u8, b: u8, c: u8, d: u8) -> u8 {
    ((a as u16 + b as u16 + c as u16 + d as u16 + 2) >> 2) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Frame {
        let mut f = Frame::new(64, 64);
        for (i, s) in f.planes[0].iter_mut().enumerate() {
            *s = (i % 64 * 2 + i / 64) as u8;
        }
        for (p, plane) in f.planes[1..].iter_mut().enumerate() {
            for (i, s) in plane.iter_mut().enumerate() {
                *s = (i % 32 * 2 + i / 32 + 100 * p) as u8;
            }
        }
        f
    }

    fn predict(lines: Lines, at: (usize, usize), by: Vector, place: Place, mix: bool) -> Macroblock {
        let mut m = Macroblock { y: [0; 256], c: [[0; 64]; 2] };
        m.predict(place, &picture(), lines, at, by, mix);
        m
    }

    const WHOLE: Place = Place { first: 0, step: 1, count: 16 };

    #[test]
    fn whole_and_half_samples() {
        let m = predict(Lines::All, (16, 16), [0, 0], WHOLE, false);
        assert_eq!((m.y[0], m.y[17], m.c[0][0], m.c[1][9]), (48, 51, 24, 127));
        // Half a sample right: 49 = (48 + 50) / 2. The colours move by a
        // quarter, which is none.
        assert_eq!(predict(Lines::All, (16, 16), [1, 0], WHOLE, false).y[0], 49);
        // Between 48 and 49, rounded up.
        assert_eq!(predict(Lines::All, (16, 16), [0, 1], WHOLE, false).y[0], 49);
        assert_eq!(predict(Lines::All, (16, 16), [-3, 1], WHOLE, false).y[0], 46);
        // Three halves back are one and a half in full samples, and in the
        // colours -3 / 2 = -1: half a sample.
        assert_eq!(predict(Lines::All, (16, 16), [-3, 0], WHOLE, false).c[0][0], 23);
        // The mean with nothing.
        assert_eq!(predict(Lines::All, (16, 16), [0, 0], WHOLE, true).y[0], 24);
    }

    #[test]
    fn every_other_line() {
        let place = Place { first: 1, step: 2, count: 8 };
        let m = predict(Lines::Bottom, (0, 8), [0, 2], place, false);
        // Line 9 of the lower field is line 19; it goes to line 1 of the block.
        assert_eq!((m.y[16], m.y[48], m.y[0]), (19, 21, 0));
        // Line 4 of the lower field of the colours is line 9, and half on is 10.
        assert_eq!((m.c[0][8], m.c[0][24]), (10, 12));
        let lower = Place { first: 8, step: 1, count: 8 };
        let m = predict(Lines::Top, (0, 8), [0, 0], lower, false);
        assert_eq!((m.y[128], m.y[112], m.c[0][32], m.c[0][24]), (16, 0, 8, 0));
    }

    #[test]
    fn vectors_out_of_the_picture_stop_at_its_edge() {
        for by in [[-900, -900], [900, 901], [901, -900]] {
            predict(Lines::All, (32, 32), by, WHOLE, false);
            predict(Lines::Bottom, (48, 16), by, Place { first: 0, step: 1, count: 16 }, true);
        }
    }
}
