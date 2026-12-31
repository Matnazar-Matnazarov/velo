//! What containers without headers leave to be read from the streams
//! themselves: picture size and colours (H.264, HEVC) and sound frames (AAC,
//! MP3, AC-3, DTS).

use velo_core::{Codes, Interlacing};

/// Reads bits, most significant first. Past the end everything is an error.
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    /// Of a NAL unit after its `skip` header bytes, without the bytes put in
    /// to keep start codes from appearing in it.
    fn of_nal(nal: &[u8], skip: usize) -> Self {
        let mut data = Vec::with_capacity(nal.len().min(512));
        let mut zeros = 0;
        // Parameter sets are short; what is of interest is at their start.
        for &b in nal.iter().skip(skip).take(1024) {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Self { data, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let b = *self.data.get(self.at / 8)?;
        let v = b >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(v as u32)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |a, _| Some(a << 1 | self.bit()?))
    }

    fn skip(&mut self, n: usize) {
        self.at += n;
    }

    /// Exp-Golomb, unsigned.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.bits(zeros)?)
    }

    fn se(&mut self) -> Option<i32> {
        let v = self.ue()?;
        Some(if v % 2 == 1 { v.div_ceil(2) as i32 } else { -((v / 2) as i32) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub pixel_aspect: f32,
    pub codes: Codes,
    pub interlacing: Option<Interlacing>,
}

impl Size {
    pub fn sane(self) -> Option<Self> {
        ((1..=16384).contains(&self.width) && (1..=16384).contains(&self.height)).then_some(self)
    }
}

/// The NAL units of an Annex-B stream, without their start codes.
pub fn nal_units(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = start_code(b, 0);
    std::iter::from_fn(move || {
        let from = at?;
        at = start_code(b, from);
        let end = at.map_or(b.len(), |n| n - 3);
        // A fourth byte of the next start code, or padding.
        let mut nal = &b[from..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        Some(nal)
    })
}

/// Offset after the first `00 00 01` at or after `from`.
pub fn start_code(b: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 3 <= b.len() {
        match b[i + 2] {
            0 => i += 1,
            1 if b[i] == 0 && b[i + 1] == 0 => return Some(i + 3),
            _ => i += 3,
        }
    }
    None
}

/// Picture size, if `nal` is an H.264 sequence parameter set.
pub fn h264_size(nal: &[u8]) -> Option<Size> {
    if nal.first()? & 0x1f != 7 {
        return None;
    }
    let mut b = Bits::of_nal(nal, 1);
    let profile = b.bits(8)?;
    b.skip(16);
    b.ue()?;
    let mut chroma = 1;
    let mut separate = 0;
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = b.ue()?;
        if chroma == 3 {
            separate = b.bit()?;
        }
        b.ue()?;
        b.ue()?;
        b.skip(1);
        if b.bit()? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.bit()? == 1 {
                    let (mut last, mut next) = (8i32, 8i32);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + b.se()?) & 0xff;
                        }
                        last = if next == 0 { last } else { next };
                    }
                }
            }
        }
    }
    let number_bits = b.ue()?.min(12) as u8 + 4;
    match b.ue()? {
        0 => drop(b.ue()?),
        1 => {
            b.skip(1);
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()?.min(255) {
                b.se()?;
            }
        }
        _ => {}
    }
    b.ue()?;
    b.skip(1);
    let across = b.ue()?.checked_add(1)?;
    let down = b.ue()?.checked_add(1)?;
    let frames_only = b.bit()?;
    let mixed = frames_only == 0 && b.bit()? == 1;
    let interlacing = (frames_only == 0).then_some(Interlacing { mixed, number_bits, separate: separate == 1 });
    b.skip(1);
    let rows = 2 - frames_only;
    let (mut width, mut height) = (across.checked_mul(16)?, down.checked_mul(16 * rows)?);
    if b.bit()? == 1 {
        let (l, r, t, d) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        let kind = if separate == 1 { 0 } else { chroma };
        let (ux, uy) = (if matches!(kind, 1 | 2) { 2 } else { 1 }, if kind == 1 { 2 * rows } else { rows });
        width = width.checked_sub(l.checked_add(r)?.checked_mul(ux)?)?;
        height = height.checked_sub(t.checked_add(d)?.checked_mul(uy)?)?;
    }
    let (pixel_aspect, codes) = display(&mut b);
    Size { width, height, pixel_aspect, codes, interlacing }.sane()
}

/// Pixel shape and colours from the start of the optional display part, which
/// both codecs write alike.
fn display(b: &mut Bits) -> (f32, Codes) {
    let (mut aspect, mut codes) = (1.0, Codes::default());
    // What comes before a cut is still good.
    let _ = read_display(b, &mut aspect, &mut codes);
    (aspect, codes)
}

fn read_display(b: &mut Bits, aspect: &mut f32, codes: &mut Codes) -> Option<()> {
    const KNOWN: [(u8, u8); 16] = [
        (1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11),
        (80, 33), (18, 11), (15, 11), (64, 33), (160, 99), (4, 3), (3, 2), (2, 1),
    ];
    if b.bit()? == 0 {
        return None;
    }
    if b.bit()? == 1 {
        let (w, h) = match b.bits(8)? {
            255 => (b.bits(16)? as f32, b.bits(16)? as f32),
            n => KNOWN.get((n as usize).wrapping_sub(1)).map_or((1.0, 1.0), |&(w, h)| (w as f32, h as f32)),
        };
        if (0.1..10.0).contains(&(w / h)) {
            *aspect = w / h;
        }
    }
    // Overscan, then the kind of signal.
    if b.bit()? == 1 {
        b.skip(1);
    }
    if b.bit()? == 1 {
        b.skip(3);
        codes.full_range = Some(b.bit()? == 1);
        if b.bit()? == 1 {
            let [primaries, transfer, matrix] = [b.bits(8)?, b.bits(8)?, b.bits(8)?].map(|v| v as u8);
            *codes = Codes { primaries, transfer, matrix, ..*codes };
        }
    }
    Some(())
}

/// Picture size, if `nal` is an HEVC sequence parameter set.
pub fn hevc_size(nal: &[u8]) -> Option<Size> {
    if nal.first()? >> 1 & 0x3f != 33 {
        return None;
    }
    let mut b = Bits::of_nal(nal, 2);
    b.skip(4);
    let layers = b.bits(3)?;
    b.skip(1);
    // Profile, compatibility flags and level of the whole, then of the parts.
    b.skip(88 + 8);
    let mut parts = Vec::new();
    for _ in 0..layers {
        parts.push((b.bit()?, b.bit()?));
    }
    if layers > 0 {
        b.skip(2 * (8 - layers as usize));
    }
    for (profile, level) in parts {
        b.skip(88 * profile as usize + 8 * level as usize);
    }
    b.ue()?;
    let chroma = b.ue()?;
    if chroma == 3 {
        b.skip(1);
    }
    let (mut width, mut height) = (b.ue()?, b.ue()?);
    if b.bit()? == 1 {
        let (l, r, t, d) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        let (ux, uy) = (if matches!(chroma, 1 | 2) { 2 } else { 1 }, if chroma == 1 { 2 } else { 1 });
        width = width.checked_sub(l.checked_add(r)?.checked_mul(ux)?)?;
        height = height.checked_sub(t.checked_add(d)?.checked_mul(uy)?)?;
    }
    let (pixel_aspect, codes) = if hevc_tools(&mut b, layers).is_some() { display(&mut b) } else { Default::default() };
    let pixel_aspect = if pixel_aspect > 0.0 { pixel_aspect } else { 1.0 };
    Size { width, height, pixel_aspect, codes, interlacing: None }.sane()
}

/// Goes past what lies between the size and the display part of an HEVC
/// sequence parameter set.
fn hevc_tools(b: &mut Bits, layers: u32) -> Option<()> {
    b.ue()?;
    b.ue()?;
    let order_bits = b.ue()?.checked_add(4)?;
    let described = if b.bit()? == 1 { layers + 1 } else { 1 };
    // Buffer sizes for every layer or for all, then six block sizes and depths.
    for _ in 0..3 * described + 6 {
        b.ue()?;
    }
    if b.bit()? == 1 && b.bit()? == 1 {
        scaling_lists(b)?;
    }
    b.skip(2);
    if b.bit()? == 1 {
        // Uncompressed blocks.
        b.skip(8);
        b.ue()?;
        b.ue()?;
        b.skip(1);
    }
    let sets = b.ue()?;
    if sets > 64 {
        return None;
    }
    let mut last = Vec::new();
    for i in 0..sets {
        last = references(b, (i > 0).then_some(&last))?;
    }
    if b.bit()? == 1 {
        for _ in 0..b.ue()?.min(32) {
            b.skip(order_bits as usize + 1);
        }
    }
    b.skip(2);
    Some(())
}

fn scaling_lists(b: &mut Bits) -> Option<()> {
    for size in 0..4 {
        for _ in 0..if size == 3 { 2 } else { 6 } {
            if b.bit()? == 0 {
                b.ue()?;
                continue;
            }
            let numbers = if size == 0 { 16 } else { 64 };
            for _ in 0..numbers + (size > 1) as u32 {
                b.se()?;
            }
        }
    }
    Some(())
}

/// Distances of the pictures in a set of references: those before, then those
/// after, the nearest first. `last` is the set before this one, which it may be
/// written as a change of.
fn references(b: &mut Bits, last: Option<&Vec<i32>>) -> Option<Vec<i32>> {
    let mut out = Vec::new();
    if let Some(last) = last
        && b.bit()? == 1
    {
        let back = b.bit()? == 1;
        let by = b.ue()?.checked_add(1).filter(|&n| n <= 1 << 15)? as i32;
        let by = if back { -by } else { by };
        for &d in last.iter().chain([&0]) {
            let used = b.bit()? == 1 || b.bit()? == 1;
            if used && d + by != 0 {
                out.push(d + by);
            }
        }
        out.sort_by_key(|&d| (d > 0, d.abs()));
    } else {
        let (before, after) = (b.ue()?, b.ue()?);
        if before > 16 || after > 16 {
            return None;
        }
        for (count, sign) in [(before, -1), (after, 1)] {
            let mut d = 0;
            for _ in 0..count {
                d += b.ue()?.checked_add(1).filter(|&n| n <= 1 << 15)? as i32;
                b.skip(1);
                out.push(d * sign);
            }
        }
    }
    (out.len() <= 16).then_some(out)
}

/// One compressed sound frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioFrame {
    /// Bytes, header included.
    pub size: usize,
    pub header: usize,
    pub rate: u32,
    pub channels: u16,
    pub samples: u32,
    /// MPEG audio layer; for AC-3 the version of its format, which is above 10
    /// for E-AC-3; else 0.
    pub layer: u8,
    /// MPEG-4 AudioSpecificConfig (AAC only).
    pub config: [u8; 2],
}

impl AudioFrame {
    #[cfg(test)]
    fn duration(&self) -> i64 {
        self.samples as i64 * 1_000_000 / self.rate as i64
    }
}

/// Header of an AAC frame in ADTS form at the start of `b`.
pub fn adts(b: &[u8]) -> Option<AudioFrame> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    if b.len() < 7 || b[0] != 0xff || b[1] & 0xf6 != 0xf0 {
        return None;
    }
    let profile = b[2] >> 6;
    let index = b[2] >> 2 & 15;
    let layout = (b[2] & 1) << 2 | b[3] >> 6;
    let size = (b[3] as usize & 3) << 11 | (b[4] as usize) << 3 | b[5] as usize >> 5;
    let header = if b[1] & 1 == 1 { 7 } else { 9 };
    let rate = *RATES.get(index as usize)?;
    // 0 means the layout is described in the data; stereo is the usual one.
    let layout = if layout == 0 { 2 } else { layout };
    if size <= header {
        return None;
    }
    Some(AudioFrame {
        size,
        header,
        rate,
        channels: if layout == 7 { 8 } else { layout as u16 },
        samples: 1024 * (b[6] as u32 % 4 + 1),
        layer: 0,
        config: [(profile + 1) << 3 | index >> 1, index << 7 | layout << 3],
    })
}

/// Header of an MPEG audio frame (layer 2 or 3) at the start of `b`.
pub fn mpeg_audio(b: &[u8]) -> Option<AudioFrame> {
    // kbit/s: MPEG-1 layer 2 and 3, then the lower rates of MPEG-2, both layers.
    const L2: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const LOW: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    if b.len() < 4 || b[0] != 0xff || b[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version = b[1] >> 3 & 3;
    let layer = 4 - (b[1] >> 1 & 3);
    if version == 1 || !matches!(layer, 2 | 3) {
        return None;
    }
    let one = version == 3;
    let kbits = *match (one, layer) {
        (true, 2) => &L2,
        (true, _) => &L3,
        _ => &LOW,
    }
    .get(b[2] as usize >> 4)?;
    let rate = *[44100u32, 48000, 32000].get(b[2] as usize >> 2 & 3)? >> match version { 3 => 0, 2 => 1, _ => 2 };
    let samples = if layer == 2 || one { 1152 } else { 576 };
    let size = (samples / 8 * kbits * 1000 / rate + (b[2] as u32 >> 1 & 1)) as usize;
    if kbits == 0 || size <= 4 {
        return None;
    }
    let channels = if b[3] >> 6 == 3 { 1 } else { 2 };
    Some(AudioFrame { size, header: 0, rate, channels, samples, layer, config: [0; 2] })
}

/// Header of an AC-3 or E-AC-3 frame at the start of `b`. Frames that add to
/// the one before them have no samples of their own.
pub fn ac3(b: &[u8]) -> Option<AudioFrame> {
    const KBITS: [usize; 19] =
        [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640];
    const RATES: [u32; 3] = [48000, 44100, 32000];
    if b.len() < 8 || b[..2] != [0x0b, 0x77] {
        return None;
    }
    let version = b[5] >> 3;
    let index = (b[4] >> 6) as usize;
    let (size, rate, samples, mode, low);
    if version <= 10 {
        let kbits = *KBITS.get((b[4] & 0x3f) as usize / 2)?;
        size = match index {
            0 => kbits * 4,
            // Words of 16 bits, rounded down, and one more in some frames.
            1 => (kbits * 96_000 / 44_100 + (b[4] & 1) as usize) * 2,
            _ => kbits * 6,
        };
        rate = *RATES.get(index)? >> version.saturating_sub(8);
        samples = 1536;
        mode = b[6] >> 5;
        // Mixing levels lie between the mode and the low effects bit.
        let levels = [mode & 1 == 1 && mode != 1, mode & 4 != 0, mode == 2].iter().filter(|&&l| l).count() * 2;
        low = u16::from_be_bytes([b[6], b[7]]) >> (12 - levels) & 1;
    } else if version <= 16 {
        size = ((b[2] as usize & 7) << 8 | b[3] as usize) * 2 + 2;
        let blocks = (b[4] >> 4 & 3) as usize;
        rate = if index == 3 { *RATES.get(blocks)? / 2 } else { RATES[index] };
        let main = b[2] >> 6 != 1 && b[2] >> 3 & 7 == 0;
        samples = if main { 256 * if index == 3 { 6 } else { [1, 2, 3, 6][blocks] } } else { 0 };
        mode = b[4] >> 1 & 7;
        low = b[4] as u16 & 1;
    } else {
        return None;
    }
    if size < 8 {
        return None;
    }
    let channels = [2, 1, 2, 3, 3, 4, 4, 5][mode as usize] + low;
    Some(AudioFrame { size, header: 0, rate, channels, samples, layer: version, config: [0; 2] })
}

/// Header of a DTS core frame at the start of `b`.
pub fn dts(b: &[u8]) -> Option<AudioFrame> {
    const RATES: [u32; 16] = [0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0];
    if b.len() < 12 || b[..4] != [0x7f, 0xfe, 0x80, 0x01] {
        return None;
    }
    let mut b = Bits { data: b[..12].to_vec(), at: 39 };
    let samples = (b.bits(7)? + 1) * 32;
    let size = b.bits(14)? as usize + 1;
    let mode = b.bits(6)? as usize;
    let rate = RATES[b.bits(4)? as usize];
    b.skip(15);
    let low = b.bits(2)?;
    if size < 96 || rate == 0 {
        return None;
    }
    let channels = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8].get(mode).copied()? + matches!(low, 1 | 2) as u16;
    Some(AudioFrame { size, header: 0, rate, channels, samples, layer: 0, config: [0; 2] })
}

/// A unit of TrueHD that tells what the stream is like, at the start of `b`.
/// One in about a hundred does.
pub fn truehd(b: &[u8]) -> Option<AudioFrame> {
    // Channels each of these bits stands for: a pair or one.
    const PAIRS: u32 = 0b0_0110_0111_1001;
    let info = b.get(..32).filter(|b| b[4..8] == [0xf8, 0x72, 0x6f, 0xba])?;
    let size = truehd_size(info)?;
    let rate = info[8] >> 4;
    let word = |at: usize| u16::from_be_bytes([info[at], info[at + 1]]) as u32;
    // Five bits for six channels at most, or thirteen for more.
    let places = match word(10) & 0x1fff {
        0 => word(9) >> 7 & 0x1f,
        all => all,
    };
    let channels = (places.count_ones() + (places & PAIRS).count_ones()) as u16;
    if rate & 7 > 2 || channels == 0 {
        return None;
    }
    let rate_of = if rate & 8 == 0 { 48_000 } else { 44_100 } << (rate & 7);
    Some(AudioFrame { size, header: 0, rate: rate_of, channels, samples: 40 << (rate & 7), layer: 0, config: [0; 2] })
}

/// Bytes of the unit of TrueHD at the start of `b`.
pub fn truehd_size(b: &[u8]) -> Option<usize> {
    let size = (u16::from_be_bytes([*b.first()?, *b.get(1)?]) & 0xfff) as usize * 2;
    (size > 4).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_split_at_both_start_codes() {
        let b = [0, 0, 0, 1, 9, 16, 0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x65, 0, 0, 3];
        let n: Vec<&[u8]> = nal_units(&b).collect();
        assert_eq!(n, [&[9u8, 16][..], &[0x67, 1, 2], &[0x65, 0, 0, 3]]);
        assert_eq!(nal_units(&[1, 2, 3]).count(), 0);
        assert_eq!(nal_units(&[]).count(), 0);
    }

    #[test]
    fn numbers_of_variable_length() {
        // 1 | 010 | 011 | 00100 | 00101 = 0, 1, 2, 3, 4
        let mut b = Bits { data: vec![0b1010_0110, 0b0100_0010, 0b1000_0000], at: 0 };
        assert_eq!([b.ue(), b.ue(), b.ue(), b.ue(), b.ue()].map(Option::unwrap), [0, 1, 2, 3, 4]);
        let mut b = Bits { data: vec![0b0100_1100, 0b1000_0101, 0], at: 0 };
        assert_eq!([b.se(), b.se(), b.se(), b.se()].map(Option::unwrap), [1, -1, 2, -2]);
        assert_eq!(Bits { data: vec![0; 8], at: 0 }.ue(), None);
        assert_eq!(Bits { data: vec![], at: 0 }.bit(), None);
    }

    #[test]
    fn aac_frames() {
        // AAC-LC, 44.1 kHz, stereo, 371 bytes, no checksum.
        let h = adts(&[0xff, 0xf1, 0x50, 0x80, 0x2e, 0x7f, 0xfc]).unwrap();
        assert_eq!((h.size, h.header, h.rate, h.channels, h.samples), (371, 7, 44100, 2, 1024));
        assert_eq!(h.config, [0x12, 0x10]);
        assert_eq!(h.duration(), 23_219);
        assert!(adts(&[0xff, 0xfb, 0x90, 0, 0, 0, 0]).is_none(), "that is MP3");
        assert!(adts(&[0xff]).is_none());
    }

    #[test]
    fn mp3_frames() {
        // MPEG-1 layer 3, 128 kbit/s, 44.1 kHz, with and without padding.
        assert_eq!(mpeg_audio(&[0xff, 0xfb, 0x90, 0x00]).unwrap().size, 417);
        assert_eq!(mpeg_audio(&[0xff, 0xfb, 0x92, 0x00]).unwrap().size, 418);
        // MPEG-1 layer 2, 192 kbit/s, 48 kHz.
        let h = mpeg_audio(&[0xff, 0xfd, 0xa4, 0x00]).unwrap();
        assert_eq!((h.size, h.rate, h.samples), (576, 48000, 1152));
        assert!(mpeg_audio(&[0xff, 0xf1, 0x50, 0x80]).is_none(), "that is AAC");
        assert!(mpeg_audio(&[0xff, 0xfb, 0xf0, 0x00]).is_none(), "no such bit rate");
    }

    #[test]
    fn ac3_frames() {
        // 48 kHz, 448 kbit/s, 5.1.
        let h = ac3(&[0x0b, 0x77, 0, 0, 0x1e, 0x40, 0xe1, 0]).unwrap();
        assert_eq!((h.size, h.rate, h.channels, h.samples, h.layer), (1792, 48000, 6, 1536, 8));
        // 44.1 kHz, 192 kbit/s, stereo, the longer of the two sizes.
        let h = ac3(&[0x0b, 0x77, 0, 0, 0x55, 0x40, 0x40, 0]).unwrap();
        assert_eq!((h.size, h.rate, h.channels), (836, 44100, 2));
        // E-AC-3, 768 bytes, six blocks, 5.1; then one that adds channels to it.
        let h = ac3(&[0x0b, 0x77, 0x01, 0x7f, 0x3f, 0x80, 0, 0]).unwrap();
        assert_eq!((h.size, h.rate, h.channels, h.samples, h.layer), (768, 48000, 6, 1536, 16));
        assert_eq!(ac3(&[0x0b, 0x77, 0x41, 0x7f, 0x3f, 0x80, 0, 0]).unwrap().samples, 0);
        assert!(ac3(&[0x0b, 0x77, 0, 0, 0xde, 0x40, 0, 0]).is_none(), "no such rate");
        assert!(ac3(&[0x0b, 0x77]).is_none());
    }

    #[test]
    fn dts_frames() {
        // 512 samples, 1006 bytes, 5 channels and low effects, 48 kHz.
        let bits = format!("{:032b}1{:05b}0{:07b}{:014b}{:06b}{:04b}{:015b}10{:09b}", 0x7ffe_8001u32, 31, 15, 1005, 9, 13, 0, 0);
        let b: Vec<u8> = bits.as_bytes().chunks(8).map(|c| c.iter().fold(0, |a, b| a << 1 | (b - b'0'))).collect();
        let h = dts(&b).unwrap();
        assert_eq!((h.size, h.rate, h.channels, h.samples), (1006, 48000, 6, 512));
        assert!(dts(&b[..11]).is_none());
    }

    /// Whatever the bytes, no panic and no absurd size.
    #[test]
    fn nonsense_is_harmless() {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for n in 0..20_000 {
            let mut b: Vec<u8> = (0..n % 90)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            if let Some(f) = b.first_mut() {
                *f = if n % 2 == 0 { 0x67 } else { 0x42 };
            }
            for s in [h264_size(&b), hevc_size(&b)].into_iter().flatten() {
                assert!(s.width <= 16384 && s.height <= 16384);
            }
            adts(&b);
            mpeg_audio(&b);
            for sync in [&[0x0b, 0x77][..], &[0x7f, 0xfe, 0x80, 0x01]] {
                if b.len() >= sync.len() {
                    b[..sync.len()].copy_from_slice(sync);
                }
                for h in [ac3(&b), dts(&b)].into_iter().flatten() {
                    assert!((8..=16384).contains(&h.size) && h.rate > 0 && (1..=9).contains(&h.channels));
                }
            }
        }
    }
}
