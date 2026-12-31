//! Slices: runs of macroblocks, each with its vectors and coefficients.

use super::bits::Bits;
use super::idct::{self, Block};
use super::motion::{Frame, Lines, Macroblock, Place, Vector};
use super::picture::{Kind, Picture};
use super::tables::{
    ADDRESS, BACKWARD, BLOCKS, DC_SIZE, END, ESCAPE, FORWARD, INTRA, KIND, MOTION, PATTERN, QUANT, RUNS, SKIP_33,
    STUFFING,
};

/// Bits that mean nothing: the rest of the slice cannot be read.
#[derive(Debug)]
pub struct Damaged;

type Result<T> = std::result::Result<T, Damaged>;

/// Everything a slice needs to know, and the pictures.
pub struct Canvas<'a> {
    pub picture: &'a Picture,
    /// Width and height in macroblocks, of the field if it is one.
    pub size: (usize, usize),
    /// Slices of very high pictures say more about where they are.
    pub tall: bool,
    pub frames: &'a mut [Frame; 3],
    /// Which of them is being drawn, and which are the one before and after.
    pub current: usize,
    pub around: [usize; 2],
    /// The second field of a frame, which may refer to the first.
    pub second: bool,
    /// The macroblocks drawn so far.
    pub done: &'a mut [bool],
}

/// How a macroblock moves.
#[derive(Clone, Copy, PartialEq)]
enum Motion {
    /// All of it by one vector.
    One,
    /// The lines of either field (in a frame), or the upper and lower half (in
    /// a field) by one each.
    Two,
    /// The mean of a field and the other one, by almost the same vector.
    Dual,
}

/// What macroblocks of a slice take over from the one before.
struct Slice<'a> {
    bits: Bits<'a>,
    /// Step of the quantiser.
    step: i32,
    /// Means of the last blocks.
    dc: [i32; 3],
    /// Last vectors: first and second, forward and backward.
    last: [[Vector; 2]; 2],
    /// Directions the last macroblock was predicted from.
    toward: u8,
}

/// Decodes the slice that starts in this row of macroblocks.
pub fn decode(c: &mut Canvas, row: usize, data: &[u8]) -> Result<()> {
    let mut bits = Bits::new(data);
    let row = if c.tall { row | (bits.get(3) as usize) << 7 } else { row };
    let step = c.picture.step(bits.get(5));
    while bits.flag() {
        bits.get(8);
    }
    let mut s = Slice { bits, step, dc: [0; 3], last: Default::default(), toward: 0 };
    s.reset_dc(c.picture);
    let (width, all) = (c.size.0, c.size.0 * c.size.1);
    // The first address counts from the start of the row.
    let mut at = row * width + s.address()? - 1;
    loop {
        if at >= all {
            return Err(Damaged);
        }
        let mut m = Macroblock { y: [0; 256], c: [[0; 64]; 2] };
        s.macroblock(c, &mut m, (at % width, at / width))?;
        store(c, &m, at);
        s.bits.fill();
        // The slice ends where the next start code follows, or nothing.
        if s.bits.peek(23) == 0 {
            return Ok(());
        }
        let next = at + s.address()?;
        if next > all {
            return Err(Damaged);
        }
        for skipped in at + 1..next {
            s.skipped(c, &mut m, (skipped % width, skipped / width))?;
            store(c, &m, skipped);
        }
        at = next;
    }
}

fn store(c: &mut Canvas, m: &Macroblock, at: usize) {
    let (x, y) = (at % c.size.0, at / c.size.0);
    let (first, step) = c.picture.field.map_or(Lines::All, Lines::field).walk();
    let f = &mut c.frames[c.current];
    let [luma, cb, cr] = &mut f.planes;
    write::<16>(&m.y, &mut luma[(y * 16 * step + first) * f.strides[0] + x * 16..], step * f.strides[0]);
    write::<8>(&m.c[0], &mut cb[(y * 8 * step + first) * f.strides[1] + x * 8..], step * f.strides[1]);
    write::<8>(&m.c[1], &mut cr[(y * 8 * step + first) * f.strides[2] + x * 8..], step * f.strides[2]);
    c.done[at] = true;
}

#[inline(always)]
fn write<const W: usize>(from: &[u8], to: &mut [u8], step: usize) {
    for (line, to) in from.as_chunks::<W>().0.iter().zip(to.chunks_mut(step)) {
        to[..W].copy_from_slice(line);
    }
}

impl Slice<'_> {
    fn address(&mut self) -> Result<usize> {
        let mut sum = 0;
        loop {
            self.bits.fill();
            let e = ADDRESS.get(self.bits.peek(11));
            self.bits.skip(e.len as u32);
            match e.value {
                _ if e.len == 0 => return Err(Damaged),
                SKIP_33 => sum += 33,
                STUFFING => {}
                n => return Ok(sum + n as usize),
            }
        }
    }

    fn reset_dc(&mut self, p: &Picture) {
        self.dc = [1 << (10 - p.dc_shift); 3];
    }

    fn macroblock(&mut self, c: &Canvas, m: &mut Macroblock, at: (usize, usize)) -> Result<()> {
        let p = c.picture;
        self.bits.fill();
        let e = KIND[p.kind as usize].get(self.bits.peek(6));
        if e.len == 0 {
            return Err(Damaged);
        }
        self.bits.skip(e.len as u32);
        let kind = e.value;
        let mut motion = Motion::One;
        if kind & (FORWARD | BACKWARD) != 0 && !p.plain {
            motion = match (self.bits.take(2), p.field) {
                (1, None) | (2, Some(_)) => Motion::Two,
                (2, None) | (1, Some(_)) => Motion::One,
                (3, _) if p.kind == Kind::P => Motion::Dual,
                _ => return Err(Damaged),
            };
        }
        // The lines of either field are transformed by themselves.
        let split = kind & (INTRA | PATTERN) != 0 && !p.plain && p.field.is_none() && self.bits.take(1) == 1;
        if kind & QUANT != 0 {
            self.step = p.step(self.bits.take(5));
        }

        if kind & INTRA != 0 {
            if p.spare_vectors {
                self.vectors(p, 0, Motion::One)?;
                self.bits.get(1);
            } else {
                self.last = Default::default();
            }
            self.toward = 0;
            for i in 0..6 {
                let mut block: Block = [0; 64];
                let more = self.intra(p, i, &mut block)?;
                add(m, i, split, &block, more);
            }
            return Ok(());
        }

        self.reset_dc(p);
        self.toward = kind & (FORWARD | BACKWARD);
        if self.toward == 0 {
            // Predicted from the same place.
            self.last = Default::default();
            self.stay(c, m, at, FORWARD);
        }
        for (s, way) in [FORWARD, BACKWARD].into_iter().enumerate() {
            if kind & way != 0 {
                let (vectors, fields, change) = self.vectors(p, s, motion)?;
                let mix = s == 1 && kind & FORWARD != 0;
                predict(c, m, at, s, motion, vectors, fields, change, mix);
            }
        }
        if kind & PATTERN != 0 {
            self.bits.fill();
            let e = BLOCKS.get(self.bits.peek(9));
            if e.len == 0 {
                return Err(Damaged);
            }
            self.bits.skip(e.len as u32);
            for i in (0..6).filter(|i| e.value & 32 >> i != 0) {
                let mut block: Block = [0; 64];
                let more = self.difference(p, &mut block)?;
                add(m, i, split, &block, more);
            }
        }
        Ok(())
    }

    /// A macroblock that is not in the stream: nothing changes in it.
    fn skipped(&mut self, c: &Canvas, m: &mut Macroblock, at: (usize, usize)) -> Result<()> {
        self.reset_dc(c.picture);
        match c.picture.kind {
            Kind::I => return Err(Damaged),
            Kind::P => {
                self.last = Default::default();
                self.stay(c, m, at, FORWARD);
            }
            // As the one before.
            Kind::B => self.stay(c, m, at, self.toward),
        }
        Ok(())
    }

    /// Predicts by the last vectors, field from the same field.
    fn stay(&self, c: &Canvas, m: &mut Macroblock, at: (usize, usize), toward: u8) {
        let same = c.picture.field.unwrap_or(false);
        for (s, way) in [FORWARD, BACKWARD].into_iter().enumerate() {
            if toward & way != 0 {
                let v = self.last[0][s];
                predict(c, m, at, s, Motion::One, [v, v], [same; 2], [0; 2], s == 1 && toward & FORWARD != 0);
            }
        }
    }

    /// Reads the vectors of one direction, the fields they point into (`true`
    /// is the lower) and how the other of a dual one differs.
    fn vectors(&mut self, p: &Picture, s: usize, motion: Motion) -> Result<([Vector; 2], [bool; 2], Vector)> {
        // Those between fields count lines of a field, also in a frame.
        let halved = p.field.is_none() && motion != Motion::One;
        let mut fields = [false; 2];
        let mut change = [0; 2];
        let count = if motion == Motion::Two { 2 } else { 1 };
        for (r, field) in fields.iter_mut().enumerate().take(count) {
            if motion != Motion::Dual && (motion == Motion::Two || p.field.is_some()) {
                *field = self.bits.flag();
            }
            for (t, change) in change.iter_mut().enumerate() {
                let by = self.vector(p.range[s][t])?;
                let halved = halved && t == 1;
                let last = &mut self.last[r][s][t];
                // Vectors wrap around at the end of their range.
                let bits = 28 - p.range[s][t] as u32;
                let v = ((if halved { *last >> 1 } else { *last }) + by) << bits >> bits;
                *last = if halved { v * 2 } else { v };
                if motion == Motion::Dual {
                    self.bits.fill();
                    *change = match self.bits.peek(2) {
                        0b10 => 1,
                        0b11 => -1,
                        _ => 0,
                    };
                    self.bits.skip(if *change == 0 { 1 } else { 2 });
                }
            }
        }
        if count == 1 {
            (self.last[1][s], fields[1]) = (self.last[0][s], fields[0]);
        }
        let used = |r: usize| {
            let [x, y] = self.last[r][s];
            let v = [x, if halved { y >> 1 } else { y }];
            if p.whole[s] { v.map(|v| v * 2) } else { v }
        };
        Ok(([used(0), used(1)], fields, change))
    }

    /// The change of one part of a vector.
    fn vector(&mut self, range: u8) -> Result<i32> {
        self.bits.fill();
        let e = MOTION.get(self.bits.peek(10));
        if e.len == 0 {
            return Err(Damaged);
        }
        self.bits.skip(e.len as u32);
        if e.value == 0 {
            return Ok(0);
        }
        let less = self.bits.take(1) == 1;
        let rest = range as u32 - 1;
        let v = ((e.value as i32 - 1) << rest) + if rest > 0 { self.bits.take(rest) as i32 } else { 0 } + 1;
        Ok(if less { -v } else { v })
    }

    /// Reads a block that is not a difference to anything. Returns whether
    /// there is more to it than its mean.
    fn intra(&mut self, p: &Picture, i: usize, block: &mut Block) -> Result<bool> {
        let color = i.saturating_sub(3);
        self.bits.fill();
        let e = DC_SIZE[(i > 3) as usize].get(self.bits.peek(10));
        self.bits.skip(e.len as u32);
        if e.value > 0 {
            let n = e.value as u32;
            let v = self.bits.take(n) as i32;
            // Those that begin with a zero are negative.
            self.dc[color] += if v >> (n - 1) == 0 { v + 1 - (1 << n) } else { v };
        }
        block[0] = (self.dc[color] << p.dc_shift).clamp(-2048, 2047) as i16;
        self.coefficients::<true>(p, 1, block)
    }

    fn difference(&mut self, p: &Picture, block: &mut Block) -> Result<bool> {
        self.bits.fill();
        let mut first = 0;
        // A one as the very first has a shorter code: no block is empty.
        if self.bits.peek(1) == 1 {
            let less = self.bits.take(2) & 1 == 1;
            block[0] = coefficient::<false>(p, 1, p.order[1][0].1, self.step, less);
            first = 1;
        }
        self.coefficients::<false>(p, first, block)
    }

    /// Reads coefficients from the place `at` on, up to the end of the block.
    /// Returns whether there are any but the first.
    #[inline(always)]
    fn coefficients<const INTRA: bool>(&mut self, p: &Picture, mut at: usize, block: &mut Block) -> Result<bool> {
        let table = &RUNS[(INTRA && p.second_table) as usize];
        let order = &p.order[!INTRA as usize];
        let (step, mut sum) = (self.step, block[0]);
        let mut more = false;
        loop {
            self.bits.fill();
            let e = table.get(self.bits.peek(16));
            self.bits.skip(e.len as u32);
            let (level, less) = match e.value.zeros {
                _ if e.len == 0 => return Err(Damaged),
                END => break,
                ESCAPE => {
                    at += self.bits.take(6) as usize;
                    let v = self.escaped(p.mpeg1);
                    (v.abs(), v < 0)
                }
                zeros => {
                    at += zeros as usize;
                    (e.value.level as i32, self.bits.take(1) == 1)
                }
            };
            let Some(&(to, weight)) = order.get(at) else { return Err(Damaged) };
            let v = coefficient::<INTRA>(p, level, weight, step, less);
            block[to as usize & 63] = v;
            sum ^= v;
            more |= at > 0;
            at += 1;
        }
        // An even sum could be rounded either way by different decoders.
        if !p.mpeg1 && sum & 1 == 0 {
            block[63] ^= 1;
            // Alone with the mean it matters only halfway between two numbers.
            more |= block[0] & 7 == 4;
        }
        Ok(more)
    }

    fn escaped(&mut self, mpeg1: bool) -> i32 {
        if !mpeg1 {
            return (self.bits.take(12) << 20) as i32 >> 20;
        }
        match self.bits.take(8) as u8 as i8 {
            0 => self.bits.take(8) as i32,
            -128 => self.bits.take(8) as i32 - 256,
            v => v as i32,
        }
    }
}

/// The coefficient that `level` stands for.
#[inline(always)]
fn coefficient<const INTRA: bool>(p: &Picture, level: i32, weight: u8, step: i32, less: bool) -> i16 {
    let by = weight as i32 * step;
    let mut v = if INTRA { (level * by) >> 4 } else { ((2 * level + 1) * by) >> 5 };
    // Different decoders are kept from drifting apart by odd numbers only.
    if p.mpeg1 && v > 0 {
        v = (v - 1) | 1;
    }
    if less { -v.min(2048) as i16 } else { v.min(2047) as i16 }
}

/// Adds block `i` of a macroblock to its prediction.
fn add(m: &mut Macroblock, i: usize, split: bool, block: &Block, more: bool) {
    let (to, step): (&mut [u8], usize) = match i {
        0..4 if split => (&mut m.y[i % 2 * 8 + i / 2 * 16..], 32),
        0..4 => (&mut m.y[i % 2 * 8 + i / 2 * 128..], 16),
        _ => (&mut m.c[i - 4], 8),
    };
    if more { idct::add_block(block, to, step) } else { idct::add_mean(block[0] as i32, to, step) }
}

/// Predicts a macroblock from the picture before (`s` 0) or after (1).
#[allow(clippy::too_many_arguments)]
fn predict(
    c: &Canvas,
    m: &mut Macroblock,
    (x, y): (usize, usize),
    s: usize,
    motion: Motion,
    vectors: [Vector; 2],
    fields: [bool; 2],
    change: Vector,
    mix: bool,
) {
    let p = c.picture;
    let from = &c.frames[c.around[s]];
    let (x, y) = (x * 16, y * 16);
    let whole = Place { first: 0, step: 1, count: 16 };
    let Some(field) = p.field else {
        if motion == Motion::One {
            return m.predict(whole, from, Lines::All, (x, y), vectors[0], mix);
        }
        for (r, lower) in [false, true].into_iter().enumerate() {
            let place = Place { first: r, step: 2, count: 8 };
            if motion == Motion::Two {
                m.predict(place, from, Lines::field(fields[r]), (x, y / 2), vectors[r], mix);
            } else {
                m.predict(place, from, Lines::field(lower), (x, y / 2), vectors[0], false);
                // The other field is one or three halves of a frame away.
                let far = if lower == p.top_first { 3 } else { 1 };
                m.predict(place, from, Lines::field(!lower), (x, y / 2), dual(vectors[0], far, change, lower), true);
            }
        }
        return;
    };
    // The first field of this very frame is nearer than that of the last one.
    let of = |lower: bool| if s == 0 && c.second && p.kind == Kind::P && lower != field { &c.frames[c.current] } else { from };
    match motion {
        Motion::One => m.predict(whole, of(fields[0]), Lines::field(fields[0]), (x, y), vectors[0], mix),
        Motion::Two => {
            for r in 0..2 {
                let place = Place { first: r * 8, step: 1, count: 8 };
                m.predict(place, of(fields[r]), Lines::field(fields[r]), (x, y + r * 8), vectors[r], mix);
            }
        }
        Motion::Dual => {
            m.predict(whole, of(field), Lines::field(field), (x, y), vectors[0], false);
            m.predict(whole, of(!field), Lines::field(!field), (x, y), dual(vectors[0], 1, change, field), true);
        }
    }
}

/// The vector into the other field: as long as the time to it, in halves of
/// that to the same one, and moved by the half line that fields are apart.
fn dual([x, y]: Vector, far: i32, change: Vector, lower: bool) -> Vector {
    let part = |v: i32| (v * far + (v > 0) as i32) >> 1;
    [part(x) + change[0], part(y) + change[1] + if lower { 1 } else { -1 }]
}
