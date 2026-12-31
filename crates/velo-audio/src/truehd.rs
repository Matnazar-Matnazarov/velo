//! Dolby TrueHD, which gives back every bit of the original.
//!
//! A stream is made of short units with one to four parts ("substreams"). The
//! first alone gives stereo, each further one adds channels. All are used, also
//! for two speakers: not every encoder puts speech into the first. A channel is
//! what is left after two linear predictions, and at the end matrices turn the
//! coded channels into those that are heard. The fourth part has the objects of
//! Dolby Atmos, whose sound is already in the other channels.

use velo_core::{Error, Result};

use crate::mix::Place;

/// Channels at most, and those with noise that matrices may use after them.
const CHANNELS: usize = 8;
const COLUMNS: usize = CHANNELS + 2;
/// Moments in the longest unit, at 192 kHz.
const LONGEST: usize = 160;
/// How far back predictions look.
const BACK: usize = 8;
const PARTS: usize = 3;

/// Which parameters may be changed, as bits.
const FLAGS: u32 = 1;
const OFFSET: u32 = 1 << 1;
const RECURSIVE: u32 = 1 << 2;
const DIRECT: u32 = 1 << 3;
const STEP: u32 = 1 << 4;
const SHIFT: u32 = 1 << 5;
const MATRIX: u32 = 1 << 6;
const BLOCK: u32 = 1 << 7;

fn bad(what: &str) -> Error {
    Error::Decode(format!("truehd: {what}"))
}

/// The bits of a part. Past its end come zeros; the caller looks at `at`.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    /// The next 32 bits.
    fn peek(&self) -> u32 {
        let from = self.at / 8;
        let mut b = [0u8; 8];
        match self.data.get(from..from + 8) {
            Some(all) => b.copy_from_slice(all),
            None => {
                let rest = self.data.get(from..).unwrap_or(&[]);
                b[..rest.len()].copy_from_slice(rest);
            }
        }
        (u64::from_be_bytes(b) << (self.at % 8) >> 32) as u32
    }

    /// Up to 32 bits.
    fn get(&mut self, n: u32) -> u32 {
        let v = if n == 0 { 0 } else { self.peek() >> (32 - n) };
        self.at += n as usize;
        v
    }

    fn flag(&mut self) -> bool {
        self.get(1) == 1
    }

    /// A number with a sign, of 1 to 32 bits.
    fn signed(&mut self, n: u32) -> i32 {
        let v = self.peek() as i32 >> (32 - n);
        self.at += n as usize;
        v
    }

    /// The upper bits of a sample, by one of three tables.
    fn upper(&mut self, table: usize) -> Result<i32> {
        let (value, length) = UPPER[table][(self.peek() >> 23) as usize];
        if length == 0 {
            return Err(bad("code that does not exist"));
        }
        self.at += length as usize;
        Ok(value as i32)
    }
}

/// For the next nine bits: the value and how many of them it takes.
static UPPER: [[(u8, u8); 512]; 3] = [
    lookup(&[(4, 3), (5, 3), (6, 3), (7, 3)]),
    lookup(&[(2, 2), (3, 2)]),
    lookup(&[(1, 1)]),
];

/// Codes for values far from the middle are the same in all tables; `middle`
/// has the others, with their lengths.
const fn lookup(middle: &[(u16, u8)]) -> [(u8, u8); 512] {
    let mut table = [(0, 0); 512];
    let count = 14 + middle.len();
    let mut value = 0;
    while value < count {
        let (code, length) = if value < 7 {
            (1, 9 - value as u8)
        } else if value < 7 + middle.len() {
            middle[value - 7]
        } else {
            let far = (value - 7 - middle.len()) as u8;
            // 011, 0101, 01001 and so on.
            ((1 << (far + 1)) + 1, far + 3)
        };
        let mut i = (code as usize) << (9 - length);
        let end = (code as usize + 1) << (9 - length);
        while i < end {
            table[i] = (value as u8, length);
            i += 1;
        }
        value += 1;
    }
    table
}

/// A prediction: the last `order` values, weighted.
#[derive(Clone, Copy, Default)]
struct Filter {
    order: usize,
    shift: u32,
    weights: [i32; BACK],
    /// The latest value first.
    past: [i32; BACK],
}

impl Filter {
    fn read(&mut self, b: &mut Bits, recursive: bool) -> Result<()> {
        self.order = b.get(4) as usize;
        if self.order > if recursive { 4 } else { 8 } {
            self.order = 0;
            return Err(bad("prediction from too many values"));
        }
        if self.order == 0 {
            return Ok(());
        }
        self.shift = b.get(4);
        let (bits, up) = (b.get(5), b.get(3));
        if bits == 0 || bits + up > 16 {
            return Err(bad("weights out of range"));
        }
        for w in &mut self.weights[..self.order] {
            *w = b.signed(bits) << up;
        }
        if b.flag() {
            if !recursive {
                return Err(bad("past values where there are none"));
            }
            let (bits, up) = (b.get(4), b.get(4));
            for v in &mut self.past[..self.order] {
                *v = if bits == 0 { 0 } else { b.signed(bits) << up };
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct Channel {
    direct: Filter,
    recursive: Filter,
    offset: i32,
    /// Table of the upper bits, from 1 on; 0 for none.
    table: usize,
    /// Bits of a sample that are written as they are, with those left out.
    lower: u32,
}

#[derive(Clone, Copy, Default)]
struct Matrix {
    /// The channel that is replaced by the sum of all, weighted.
    to: usize,
    /// Whether its lowest bit is written apart.
    lowest: bool,
    weights: [i32; COLUMNS],
    noise: u32,
}

/// What is known about a part from one unit to the next.
#[derive(Clone, Default)]
struct Part {
    /// Whether it has said everything about itself yet.
    started: bool,
    first: usize,
    last: usize,
    /// Which kind of noise it uses, how loud, and the next of it.
    table_noise: bool,
    noise_shift: u32,
    seed: u32,
    /// Whether blocks have their length written to them.
    checked: bool,
    /// The coded channel for each that is heard.
    from: [usize; CHANNELS],
    may_change: u32,
    matrices: [Matrix; CHANNELS],
    matrix_count: usize,
    block: usize,
    /// Per channel: how far to shift it at the end, and lowest bits that are 0.
    shift: [u32; CHANNELS],
    step: [u32; CHANNELS],
    channels: [Channel; CHANNELS],
    /// All samples since the start, folded together.
    folded: Option<u32>,
}

/// What a stream says about itself every now and then.
#[derive(Clone, PartialEq, Debug)]
struct Stream {
    rate: u32,
    /// Moments in a unit.
    length: usize,
    parts: usize,
    /// The places of the channels when all parts up to one are used.
    places: [Vec<Place>; PARTS],
}

pub struct TrueHd {
    stream: Option<Stream>,
    parts: [Part; PARTS],
    /// For each moment the coded channels, then noise.
    samples: Box<[[i32; COLUMNS]; LONGEST]>,
    lowest: Box<[[bool; CHANNELS]; LONGEST]>,
    /// Runs of samples that were not what the encoder was given.
    pub wrong: u32,
}

impl Default for TrueHd {
    fn default() -> Self {
        Self {
            stream: None,
            parts: Default::default(),
            samples: Box::new([[0; COLUMNS]; LONGEST]),
            lowest: Box::new([[false; CHANNELS]; LONGEST]),
            wrong: 0,
        }
    }
}

/// The size of the information at the start of `b`, if there is some.
fn header_size(b: &[u8]) -> Option<usize> {
    if b.len() < 28 || b[..4] != [0xf8, 0x72, 0x6f, 0xba] {
        return None;
    }
    Some(28 + if b[25] & 1 == 1 { 2 + (b[26] >> 4) as usize * 2 } else { 0 })
}

/// The places of channels by the bits that stand for them.
fn places(bits: u32) -> Vec<Place> {
    use Place::*;
    const ALL: [&[Place]; 13] = [
        &[Left, Right],
        &[Centre],
        &[Low],
        &[SideLeft, SideRight],
        // Above the front ones.
        &[Left, Right],
        // Between the front ones.
        &[Left, Right],
        &[BackLeft, BackRight],
        &[Back],
        // Above.
        &[Back],
        &[SideLeft, SideRight],
        // Wide apart.
        &[Left, Right],
        &[Centre],
        &[Low],
    ];
    ALL.iter().enumerate().filter(|(i, _)| bits >> i & 1 == 1).flat_map(|(_, p)| p.iter().copied()).collect()
}

fn header(b: &[u8]) -> Result<Stream> {
    let bits = |at: usize, n: u32| Bits { data: b, at }.get(n);
    let rate = bits(32, 4);
    if rate & 7 > 2 {
        return Err(bad("sample rate out of range"));
    }
    let parts = bits(128, 4) as usize;
    if parts == 0 || parts > 4 {
        return Err(bad("wrong number of parts"));
    }
    let (six, eight) = (places(bits(44, 5)), places(bits(51, 13)));
    let eight = if eight.is_empty() { six.clone() } else { eight };
    let stereo = vec![Place::Left, Place::Right];
    Ok(Stream {
        rate: if rate & 8 == 0 { 48_000 } else { 44_100 } << (rate & 7),
        length: 40 << (rate & 7),
        parts,
        places: [if parts == 1 { six.clone() } else { stereo }, six, eight],
    })
}

/// All bytes folded into one.
fn parity(b: &[u8]) -> u8 {
    b.iter().fold(0, |a, b| a ^ b)
}

impl Part {
    /// Everything about the part anew.
    fn restart(&mut self, b: &mut Bits, wrong: &mut u32) -> Result<()> {
        self.started = false;
        if b.get(13) != 0x31ea >> 1 {
            return Err(bad("no start of a part"));
        }
        self.table_noise = b.flag();
        b.get(16); // time
        self.first = b.get(4) as usize;
        self.last = b.get(4) as usize;
        if self.first > self.last || self.last >= CHANNELS || b.get(4) as usize != self.last {
            return Err(bad("wrong channels"));
        }
        self.noise_shift = b.get(4);
        self.seed = b.get(23);
        b.get(19);
        self.checked = b.flag();
        let check = b.get(8) as u8;
        if let Some(folded) = self.folded
            && parity(&folded.to_be_bytes()) != check
        {
            *wrong += 1;
            log::debug!("truehd: samples are not what they were");
        }
        b.get(16);
        let mut from = [None; CHANNELS];
        for channel in 0..=self.last {
            match from.get_mut(b.get(6) as usize) {
                Some(f) => *f = Some(channel),
                None => return Err(bad("a channel without a place")),
            }
        }
        for (to, from) in self.from[..=self.last].iter_mut().zip(from) {
            *to = from.ok_or_else(|| bad("a place without a channel"))?;
        }
        b.get(8); // checksum
        self.may_change = 0xff;
        self.matrix_count = 0;
        self.block = 8;
        self.folded = Some(0);
        self.shift = [0; CHANNELS];
        self.step = [0; CHANNELS];
        for c in &mut self.channels {
            (c.direct.order, c.recursive.order) = (0, 0);
            (c.offset, c.table, c.lower) = (0, 0, 24);
        }
        self.started = true;
        Ok(())
    }

    fn parameters(&mut self, b: &mut Bits, length: usize) -> Result<()> {
        if self.may_change & FLAGS != 0 && b.flag() {
            self.may_change = b.get(8);
        }
        let may = |what: u32| self.may_change & what != 0;
        if may(BLOCK) && b.flag() {
            self.block = b.get(9) as usize;
            if !(8..=length).contains(&self.block) {
                return Err(bad("block of a wrong length"));
            }
        }
        if may(MATRIX) && b.flag() {
            self.matrix_count = 0;
            let count = b.get(4) as usize;
            if count > CHANNELS {
                return Err(bad("too many matrices"));
            }
            for m in &mut self.matrices[..count] {
                *m = Matrix { to: b.get(4) as usize, ..Default::default() };
                let fine = b.get(4);
                m.lowest = b.flag();
                if m.to > self.last || fine > 14 {
                    return Err(bad("matrix out of range"));
                }
                let noise = if self.table_noise { 0 } else { 2 };
                for w in &mut m.weights[..=self.last + noise] {
                    if b.flag() {
                        *w = b.signed(fine + 2) << (14 - fine);
                    }
                }
                if self.table_noise {
                    m.noise = b.get(4);
                }
            }
            self.matrix_count = count;
        }
        if may(SHIFT) && b.flag() {
            for s in &mut self.shift[..=self.last] {
                *s = b.signed(4).max(0) as u32;
            }
        }
        if may(STEP) && b.flag() {
            for s in &mut self.step[..=self.last] {
                *s = b.get(4);
            }
        }
        for c in &mut self.channels[self.first..=self.last] {
            if !b.flag() {
                continue;
            }
            if may(DIRECT) && b.flag() {
                c.direct.read(b, false)?;
            }
            if may(RECURSIVE) && b.flag() {
                c.recursive.read(b, true)?;
            }
            if c.direct.order + c.recursive.order > BACK {
                return Err(bad("prediction from too many values"));
            }
            // Both are written with the same precision.
            if c.direct.order == 0 {
                c.direct.shift = c.recursive.shift;
            }
            if may(OFFSET) && b.flag() {
                c.offset = b.signed(15);
            }
            c.table = b.get(2) as usize;
            c.lower = b.get(5);
            if c.lower > 24 {
                return Err(bad("samples of too many bits"));
            }
        }
        if (self.first..=self.last).any(|c| self.channels[c].lower < self.step[c]) {
            return Err(bad("samples without bits"));
        }
        Ok(())
    }

    /// One block of samples, with the predictions added.
    fn samples(&mut self, b: &mut Bits, out: &mut [[i32; COLUMNS]], lowest: &mut [[bool; CHANNELS]]) -> Result<()> {
        let end = if self.checked { Some(b.at + b.get(16) as usize) } else { None };
        // What is written is a distance from the middle of its range.
        let middle: [i32; CHANNELS] = std::array::from_fn(|c| {
            let (channel, lower) = (&self.channels[c], self.channels[c].lower.saturating_sub(self.step[c]));
            match channel.table as u32 {
                0 if lower == 0 => channel.offset,
                0 => channel.offset - (1 << (lower - 1)),
                t => channel.offset - (7 << lower) - if lower + 2 >= t { 1 << (lower + 2 - t) } else { 0 },
            }
        });
        for (out, lowest) in out.iter_mut().zip(lowest) {
            for (lowest, m) in lowest.iter_mut().zip(&self.matrices[..self.matrix_count]) {
                *lowest = m.lowest && b.flag();
            }
            for c in self.first..=self.last {
                let channel = &self.channels[c];
                let upper = if channel.table > 0 { b.upper(channel.table - 1)? } else { 0 };
                let lower = channel.lower - self.step[c];
                out[c] = ((upper << lower) + b.get(lower) as i32 + middle[c]) << self.step[c];
            }
            if b.at > b.data.len() * 8 {
                return Err(bad("a part is cut off"));
            }
        }
        for c in self.first..=self.last {
            let mask = -1 << self.step[c];
            predict(&mut self.channels[c], out, c, mask);
        }
        if let Some(end) = end {
            if b.at != end {
                return Err(bad("a block has another length"));
            }
            b.get(8); // checksum
        }
        Ok(())
    }

    /// Turns coded channels into those that are heard.
    fn unmix(&mut self, samples: &mut [[i32; COLUMNS]], lowest: &[[bool; CHANNELS]], length: usize) {
        let mut noise = [0i32; LONGEST * 2];
        // As many as the next power of two after the length of a unit.
        let around = (length / 5 * 8).min(noise.len());
        if self.table_noise {
            for n in &mut noise[..around] {
                let next = self.seed >> 15 & 0xff;
                *n = NOISE[next as usize] as i32;
                self.seed = self.seed << 8 ^ next ^ next << 5;
            }
        } else {
            for s in samples.iter_mut() {
                let next = self.seed >> 7 & 0xffff;
                s[self.last + 1] = ((self.seed >> 15) as i8 as i32) << self.noise_shift;
                s[self.last + 2] = (next as i8 as i32) << self.noise_shift;
                self.seed = self.seed << 16 ^ next ^ next << 5;
            }
        }
        for (i, m) in self.matrices[..self.matrix_count].iter().enumerate() {
            let mask = -1 << self.step[m.to];
            let mut at = self.matrix_count - i;
            let step = 2 * at + 1;
            for (s, lowest) in samples.iter_mut().zip(lowest) {
                let mut sum = 0i64;
                for (s, w) in s.iter().zip(&m.weights) {
                    sum += *s as i64 * *w as i64;
                }
                if m.noise > 0 {
                    at &= around - 1;
                    sum += (noise[at] as i64) << (m.noise + 7);
                    at += step;
                }
                s[m.to] = ((sum >> 14) as i32 & mask).wrapping_add(lowest[i] as i32);
            }
        }
    }
}

fn predict(channel: &mut Channel, out: &mut [[i32; COLUMNS]], c: usize, mask: i32) {
    let (direct, recursive) = (&mut channel.direct, &mut channel.recursive);
    let shift = direct.shift;
    for out in out {
        let mut sum = 0i64;
        for (v, w) in direct.past.iter().zip(&direct.weights).take(direct.order) {
            sum += *v as i64 * *w as i64;
        }
        for (v, w) in recursive.past.iter().zip(&recursive.weights).take(recursive.order) {
            sum += *v as i64 * *w as i64;
        }
        let guess = (sum >> shift) as i32;
        let value = guess.wrapping_add(out[c]) & mask;
        direct.past.copy_within(..BACK - 1, 1);
        direct.past[0] = value;
        recursive.past.copy_within(..BACK - 1, 1);
        recursive.past[0] = value.wrapping_sub(guess);
        out[c] = value;
    }
}

impl TrueHd {
    /// Decodes the unit at the start of `data`. Calls `take` with the places of
    /// the channels, how many moments there are and what gives a sample for a
    /// channel and a moment. Returns the sample rate and the unit's size.
    pub fn decode(
        &mut self,
        data: &[u8],
        take: impl FnOnce(&[Place], usize, &dyn Fn(usize, usize) -> f32),
    ) -> Result<(u32, usize)> {
        let size = data.get(..2).map_or(0, |b| (u16::from_be_bytes([b[0], b[1]]) & 0xfff) as usize * 2);
        let unit = data.get(..size).filter(|u| u.len() > 4).ok_or_else(|| bad("a unit is cut off"))?;
        let mut at = 4;
        if let Some(n) = header_size(&unit[4..]) {
            at += n;
            let found = header(unit.get(4..at).ok_or_else(|| bad("a unit is cut off"))?)?;
            if self.stream.as_ref() != Some(&found) {
                self.parts = Default::default();
                self.stream = Some(found);
            }
        }
        let stream = self.stream.as_ref().ok_or_else(|| bad("nothing is known about the stream yet"))?;
        let used = stream.parts.min(PARTS);

        // Where the parts end, counted from the end of this list.
        let mut ends = [(0, false); PARTS];
        let list = at;
        for i in 0..stream.parts {
            let word = |at: usize| unit.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
            let entry = word(at).ok_or_else(|| bad("a unit is cut off"))?;
            at += if entry & 0x8000 != 0 { 4 } else { 2 };
            if let Some(end) = ends.get_mut(i) {
                *end = ((entry & 0xfff) as usize * 2, entry & 0x2000 != 0);
            }
        }
        let body = unit.get(at..).ok_or_else(|| bad("a unit is cut off"))?;
        let sum = parity(&unit[..4]) ^ parity(&unit[list..at]);
        if (sum >> 4 ^ sum) & 15 != 15 {
            return Err(bad("the head of a unit is damaged"));
        }

        let mut from = 0;
        let mut moments = 0;
        for (i, (end, checked)) in ends[..used].iter().enumerate() {
            let part = &mut self.parts[i];
            let data = body.get(from..*end).ok_or_else(|| bad("a part is cut off"))?;
            from = *end;
            let into = (&mut *self.samples, &mut *self.lowest);
            let read = read_part(part, data, *checked, stream.length, into, &mut self.wrong);
            match read {
                // Parts that belong together are of one length.
                Ok(n) if i == 0 || n == moments => moments = n,
                r => {
                    // Nothing after it makes sense without it.
                    self.parts[i..].iter_mut().for_each(|p| (p.started, p.folded) = (false, None));
                    return Err(r.err().unwrap_or_else(|| bad("parts of different lengths")));
                }
            }
        }
        let part = &mut self.parts[used - 1];
        let places = &stream.places[if stream.parts == 1 { 0 } else { used - 1 }];
        if places.len() != part.last + 1 {
            return Err(bad("other channels than announced"));
        }
        let samples = &mut self.samples[..moments];
        part.unmix(samples, &self.lowest[..moments], stream.length);
        let mut folded = part.folded.unwrap_or(0);
        for s in samples.iter_mut() {
            for (c, s) in s[..=part.last].iter_mut().enumerate() {
                *s <<= part.shift[c];
                folded ^= (*s as u32 & 0xff_ffff) << c;
            }
        }
        part.folded = part.folded.map(|_| folded);
        let from = part.from;
        take(places, moments, &|c, i| samples[i][from[c]] as f32 / 8_388_608.0);
        Ok((stream.rate, size))
    }

    /// Forgets the past, as after a jump.
    pub fn reset(&mut self) {
        self.parts = Default::default();
    }
}

/// Reads all blocks of a part and returns how many moments they are.
fn read_part(
    part: &mut Part,
    data: &[u8],
    checked: bool,
    length: usize,
    (samples, lowest): (&mut [[i32; COLUMNS]; LONGEST], &mut [[bool; CHANNELS]; LONGEST]),
    wrong: &mut u32,
) -> Result<usize> {
    let content = data.len().checked_sub(if checked { 2 } else { 0 }).ok_or_else(|| bad("a part is cut off"))?;
    if checked && parity(&data[..content]) ^ data[content] != 0xa9 {
        return Err(bad("a part is damaged"));
    }
    let mut b = Bits { data: &data[..content], at: 0 };
    let mut at = 0;
    loop {
        if b.flag() {
            if b.flag() {
                part.restart(&mut b, wrong)?;
            }
            if !part.started {
                return Err(bad("waiting for the start of a part"));
            }
            part.parameters(&mut b, length)?;
        }
        if !part.started {
            return Err(bad("waiting for the start of a part"));
        }
        let to = at + part.block;
        if to > length {
            return Err(bad("more samples than fit"));
        }
        part.samples(&mut b, &mut samples[at..to], &mut lowest[at..to])?;
        at = to;
        if b.flag() {
            break;
        }
    }
    b.at = b.at.next_multiple_of(16);
    // The last unit may have fewer samples than were coded.
    if content * 8 >= b.at + 32 && b.get(16) == 0xd234 {
        let less = b.get(16) as usize;
        if less & 0x2000 != 0 {
            at -= (less & 0x1fff).min(at);
        }
    }
    Ok(at)
}

/// Noise as the encoder had it.
static NOISE: [i8; 256] = [
    30, 51, 22, 54, 3, 7, -4, 38, 14, 55, 46, 81, 22, 58, -3, 2, 52, 31, -7, 51, 15, 44, 74, 30, 85, -17, 10, 33, 18,
    80, 28, 62, 10, 32, 23, 69, 72, 26, 35, 17, 73, 60, 8, 56, 2, 6, -2, -5, 51, 4, 11, 50, 66, 76, 21, 44, 33, 47, 1,
    26, 64, 48, 57, 40, 38, 16, -10, -28, 92, 22, -18, 29, -10, 5, -13, 49, 19, 24, 70, 34, 61, 48, 30, 14, -6, 25, 58,
    33, 42, 60, 67, 17, 54, 17, 22, 30, 67, 44, -9, 50, -11, 43, 40, 32, 59, 82, 13, 49, -14, 55, 60, 36, 48, 49, 31,
    47, 15, 12, 4, 65, 1, 23, 29, 39, 45, -2, 84, 69, 0, 72, 37, 57, 27, 41, -15, -16, 35, 31, 14, 61, 24, 0, 27, 24,
    16, 41, 55, 34, 53, 9, 56, 12, 25, 29, 53, 5, 20, -20, -8, 20, 13, 28, -3, 78, 38, 16, 11, 62, 46, 29, 21, 24, 46,
    65, 43, -23, 89, 18, 74, 21, 38, -12, 19, 12, -19, 8, 15, 33, 4, 57, 9, -8, 36, 35, 26, 28, 7, 83, 63, 79, 75, 11,
    3, 87, 37, 47, 34, 40, 39, 19, 20, 42, 27, 34, 39, 77, 13, 42, 59, 64, 45, -1, 32, 37, 45, -5, 53, -6, 7, 36, 50,
    23, 6, 32, 9, -21, 18, 71, 27, 52, -25, 31, 35, 42, -1, 68, 63, 52, 26, 43, 66, 37, 41, 25, 40, 70,
];
