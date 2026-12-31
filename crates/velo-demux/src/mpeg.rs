//! What the two containers of MPEG, transport and program streams, have in
//! common: pictures and sound that are written as one long run, with a time
//! only here and there.

use velo_core::{Codec, Codes, Micros, Packet, Result, pixel_aspect};

use crate::bits::{AudioFrame, Size, ac3, adts, dts, mpeg_audio, start_code, truehd, truehd_size};

/// Bytes needed to tell whether a sound frame starts, at most.
const LONGEST_HEADER: usize = 12;
/// Largest picture kept; more than this means a damaged stream.
const MAX_PICTURE: usize = 32 << 20;
/// So many pictures are kept while none of them says when it is shown.
const MOST_HELD: usize = 100;

/// Timestamps count in 90 kHz.
/// How much of a file is looked through before the place of a seek for
/// subtitles that are still on: five seconds, but not too much.
pub fn subtitles_back(len: u64, duration: Option<Micros>) -> u64 {
    let second = duration.map_or(0, |d| len as u128 * 1_000_000 / d.max(1) as u128);
    (second * 5).min(16 << 20) as u64
}

pub fn micros(ticks: i64) -> Micros {
    (ticks as i128 * 100 / 9) as Micros
}

/// The times in the header of a piece, of its first picture or frame of sound:
/// when it is shown and when it is needed. `has` tells which of them are there,
/// from the place `at` on.
pub fn stamps(b: &[u8], has: u8, at: usize) -> (Option<i64>, Option<i64>) {
    let stamp = |at: usize| -> Option<i64> {
        let b = b.get(at..at + 5)?;
        Some(
            (b[0] as i64 >> 1 & 7) << 30
                | (b[1] as i64) << 22
                | (b[2] as i64 >> 1) << 15
                | (b[3] as i64) << 7
                | b[4] as i64 >> 1,
        )
    };
    let pts = if has & 2 != 0 { stamp(at) } else { None };
    (pts, if has & 3 == 3 { stamp(at + 5) } else { pts })
}

/// A file without an index, in which places have to be tried.
pub trait Piecewise {
    /// Time of the first picture that starts at or after `pos`.
    fn time_after(&mut self, pos: u64) -> Result<Option<Micros>>;

    /// The last place between `from` and `end` where decoding can start, not
    /// after `to`, and its time.
    fn last_key(&mut self, from: u64, end: u64, to: Micros) -> Result<Option<(u64, Micros)>>;
}

/// How much is searched for a keyframe before looking further back.
pub const STEP: u64 = 2 << 20;

/// The place to start from to get to `to`, in a file of `len` bytes that
/// starts at `first`.
pub fn find_key(d: &mut impl Piecewise, first: u64, len: u64, to: Micros) -> Result<(u64, Micros)> {
    // Halve the file until the target is known to within a step.
    let (mut low, mut high) = (first, len);
    while high - low > STEP {
        let mid = low + (high - low) / 2;
        match d.time_after(mid)? {
            Some(t) if t <= to => low = mid,
            _ => high = mid,
        }
    }
    // Then look back from there.
    let mut end = (high + STEP).min(len);
    let mut from = low;
    loop {
        if let Some(k) = d.last_key(from, end, to)? {
            return Ok(k);
        }
        if from <= first {
            return Ok((first, d.time_after(first)?.unwrap_or(0)));
        }
        end = from;
        from = from.saturating_sub(STEP * 2).max(first);
    }
}

/// Times here count eighths of a tick: in those, a field of every common
/// frame rate lasts a whole number.
const PARTS: i64 = 8;

/// Kinds of picture: made of itself alone, or referring to others.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Intra,
    /// Others refer to it.
    Reference,
    /// Shown before the reference that was written before it.
    Between,
}

/// What a sequence header says, with the extension after it.
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub size: Size,
    /// How long a field, half a frame, lasts.
    field: i64,
    progressive: bool,
}

/// Reads the sequence header at the start of `b` (after its start code).
fn header(b: &[u8]) -> Option<Header> {
    // Frames per second, as a fraction.
    const RATES: [(i64, i64); 8] =
        [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (60, 1)];
    // Height of a pixel for its width in MPEG-1, where most mean square ones or
    // those of television; MPEG-2 has the shape of the whole picture instead.
    const PIXELS: [f32; 14] = [
        1.0, 0.6735, 0.7031, 0.7615, 0.8055, 0.8437, 0.8935, 0.9157, 0.9815, 1.0255, 1.0695, 1.0950, 1.1575, 1.2015,
    ];
    const PICTURES: [f64; 3] = [4.0 / 3.0, 16.0 / 9.0, 2.21];

    let b = b.get(..b.len().min(512))?;
    let mut width = (*b.first()? as u32) << 4 | *b.get(1)? as u32 >> 4;
    let mut height = (b[1] as u32 & 15) << 8 | *b.get(2)? as u32;
    let (shape, rate) = ((*b.get(3)? >> 4) as usize, (b[3] & 15) as usize);
    let (mut rate, unit) = *RATES.get(rate.wrapping_sub(1)).unwrap_or(&RATES[2]);
    let mut unit = unit;
    let (mut mpeg2, mut progressive) = (false, true);
    let mut codes = Codes::default();
    let mut at = 0;
    while let Some(next) = start_code(b, at) {
        at = next;
        let Some(e) = b.get(at..) else { break };
        match (e.first(), e.get(1).map(|v| v >> 4)) {
            (Some(0xb5), Some(1)) if e.len() >= 7 => {
                mpeg2 = true;
                progressive = e[2] & 8 != 0;
                width |= (e[2] as u32 & 1) << 13 | (e[3] as u32 >> 7) << 12;
                height |= (e[3] as u32 >> 5 & 3) << 12;
                rate *= (e[6] >> 5 & 3) as i64 + 1;
                unit *= (e[6] & 31) as i64 + 1;
            }
            (Some(0xb5), Some(2)) if e.len() >= 5 && e[1] & 1 != 0 => {
                let [primaries, transfer, matrix] = [e[2], e[3], e[4]];
                // Zero is not allowed here, and means RGB elsewhere.
                if matrix != 0 {
                    codes = Codes { primaries, transfer, matrix, full_range: None };
                }
            }
            (Some(0xb5), _) => {}
            // The headers end here.
            _ => break,
        }
    }
    let aspect = if mpeg2 {
        let shown = PICTURES.get(shape.wrapping_sub(2)).map_or((0.0, 0.0), |&a| (a, 1.0));
        pixel_aspect((width, height), shown)
    } else {
        PIXELS.get(shape.wrapping_sub(1)).map_or(1.0, |h| 1.0 / h)
    };
    Some(Header {
        size: Size { width, height, pixel_aspect: aspect, codes, interlacing: None }.sane()?,
        field: 90_000 * PARTS * unit / (2 * rate),
        progressive,
    })
}

/// The first sequence header in `b`.
pub fn mpeg2_header(b: &[u8]) -> Option<Header> {
    let mut at = 0;
    while let Some(next) = start_code(b, at) {
        at = next;
        if b.get(at) == Some(&0xb3) {
            return header(&b[at + 1..]);
        }
    }
    None
}

/// Whether a picture that needs no other starts in `b`.
pub fn starts_intra(b: &[u8]) -> bool {
    let mut at = 0;
    while let Some(next) = start_code(b, at) {
        at = next;
        if let Some([0, _, kind]) = b.get(at..at + 3) {
            return kind >> 3 & 7 == 1;
        }
    }
    false
}

/// A picture that has been cut out.
struct Cut {
    from: u64,
    data: Vec<u8>,
    kind: Kind,
    /// Its time as the container says it, in eighths of a tick.
    said: Option<i64>,
    /// How many fields it is shown for.
    fields: i64,
    /// Whether it is only one field of a frame, and then which.
    half: Option<bool>,
}

/// Cuts a run of MPEG-1 or MPEG-2 video into pictures and works out when each
/// of them is shown.
#[derive(Default)]
pub struct Pictures {
    data: Vec<u8>,
    /// How far `data` has been searched for start codes.
    searched: usize,
    /// Whether `data` starts with a picture or headers that belong to it, and
    /// whether the picture itself has begun after them.
    started: bool,
    begun: bool,
    /// Times from the container, and from which place on they hold.
    times: Vec<(usize, i64)>,
    header: Option<Header>,
    /// The last reference and what was written after it: all of that is shown
    /// before it, so its time is known when the next one comes.
    group: Vec<Cut>,
    /// Groups whose time is not known yet, and the order they are shown in.
    held: Vec<Cut>,
    order: Vec<usize>,
    /// When the next picture is shown.
    next: Option<i64>,
    /// Whether there has been a picture that needs no other.
    entered: bool,
    /// How many bytes came before `data`.
    gone: u64,
}

impl Pictures {
    /// For when the first ones have been read already.
    pub fn set_header(&mut self, h: Header) {
        self.header = Some(h);
    }

    /// Usual time of a picture on the screen.
    pub fn frame(&self) -> Micros {
        self.header.map_or(40_000, |h| micros(h.field * 2 / PARTS))
    }

    /// Takes the next piece. `pts`, in ticks, is of the first picture that
    /// starts in it. Finished pictures go to `out`, their times in ticks.
    pub fn push(&mut self, piece: &[u8], pts: Option<i64>, out: &mut Vec<Picture>) {
        self.times.extend(pts.map(|t| (self.data.len(), t * PARTS)));
        self.data.extend_from_slice(piece);
        // A start code may go on in the next piece.
        while let Some(at) = start_code(&self.data, self.searched).filter(|at| *at < self.data.len()) {
            self.searched = at;
            match self.data[at] {
                // Headers of what follows, unless they came with this one.
                0xb3 | 0xb8 if self.begun || !self.started => self.cut(at - 3, true, out),
                0 => {
                    if self.begun || !self.started {
                        self.cut(at - 3, true, out);
                    }
                    self.begun = true;
                }
                // The end of it all, or of a part.
                0xb7 if self.begun => self.cut(at - 3, false, out),
                _ => {}
            }
        }
        self.searched = self.searched.max(self.data.len().saturating_sub(3));
        if self.data.len() > MAX_PICTURE {
            self.clear();
        }
    }

    /// The stream is over: hands out what is left.
    pub fn finish(&mut self, out: &mut Vec<Picture>) {
        self.cut(self.data.len(), false, out);
        self.release(out);
    }

    /// Forgets everything but the headers, as after a jump.
    pub fn clear(&mut self) {
        *self = Self { header: self.header, ..Self::default() };
    }

    /// Ends the picture being collected at `at`; another one starts there.
    fn cut(&mut self, at: usize, more: bool, out: &mut Vec<Picture>) {
        if self.begun {
            // The last time given before the picture starts is its own.
            let said = self.times.iter().take_while(|t| t.0 == 0).last().map(|t| t.1);
            self.times.retain(|t| t.0 > 0);
            let data = self.data[..at].to_vec();
            self.sort(data, said, out);
        }
        (self.started, self.begun) = (more, false);
        self.data.drain(..at);
        self.gone += at as u64;
        self.searched = self.searched.saturating_sub(at);
        for t in &mut self.times {
            t.0 = t.0.saturating_sub(at);
        }
    }

    /// Finds out about a picture and puts it in its place.
    fn sort(&mut self, data: Vec<u8>, said: Option<i64>, out: &mut Vec<Picture>) {
        let mut kind = None;
        let (mut fields, mut half) = (2, None);
        let mut at = 0;
        while let Some(next) = start_code(&data, at) {
            at = next;
            let Some(part) = data.get(at..) else { break };
            match part {
                [0xb3, rest @ ..] => self.header = header(rest).or(self.header),
                [0, _, b, ..] => {
                    kind = match b >> 3 & 7 {
                        1 => Some(Kind::Intra),
                        2 => Some(Kind::Reference),
                        3 => Some(Kind::Between),
                        _ => None,
                    }
                }
                // How it is made up: fields, and those shown twice.
                [0xb5, a, _, c, d, ..] if a >> 4 == 8 => {
                    let (upper_first, again) = (d & 0x80 != 0, d & 2 != 0);
                    half = match c & 3 {
                        1 => Some(false),
                        2 => Some(true),
                        _ => None,
                    };
                    fields = match (self.header.is_some_and(|h| h.progressive), again) {
                        _ if half.is_some() => 1,
                        (true, true) if upper_first => 6,
                        (true, true) => 4,
                        (false, true) => 3,
                        _ => 2,
                    };
                }
                [1..=0xaf, ..] => break,
                _ => {}
            }
        }
        let Some(kind) = kind else { return };
        if let (Some(last), Some(lower)) = (self.group.last_mut(), half)
            && last.half == Some(!lower)
            && (last.kind == Kind::Between) == (kind == Kind::Between)
        {
            // The other field of the same frame.
            last.half = None;
            last.fields += fields;
            last.data.extend(data);
            return;
        }
        if kind != Kind::Between {
            self.release(out);
        }
        self.group.push(Cut { from: self.gone, data, kind, said, fields, half });
    }

    /// Everything in the group can be given its time now.
    fn release(&mut self, out: &mut Vec<Picture>) {
        // Shown first is what was written last, but for the reference.
        let (from, all) = (self.held.len(), self.held.len() + self.group.len());
        let late = self.group.first().is_some_and(|c| c.kind != Kind::Between) as usize;
        self.order.extend((from + late..all).chain(from..from + late));
        self.held.append(&mut self.group);
        let field = self.header.map_or(90_000 * PARTS / 50, |h| h.field);
        let mut now = self.next.or_else(|| {
            // Back from the first one that says when it is.
            let mut before = 0;
            self.order.iter().find_map(|&i| {
                let said = self.held[i].said.map(|t| t - before);
                before += self.held[i].fields * field;
                said
            })
        });
        if now.is_none() && self.held.len() < MOST_HELD {
            return;
        }
        let mut times = vec![0; self.held.len()];
        for i in self.order.drain(..) {
            let c = &self.held[i];
            times[i] = c.said.or(now).unwrap_or(0);
            now = Some(times[i] + c.fields * field);
        }
        self.next = now;
        for (c, time) in self.held.drain(..).zip(times) {
            // Those before the first that needs no other cannot be decoded.
            self.entered |= c.kind == Kind::Intra;
            if self.entered {
                out.push(Picture {
                    from: c.from,
                    pts: time.div_euclid(PARTS),
                    duration: micros(c.fields * field / PARTS),
                    keyframe: c.kind == Kind::Intra,
                    data: c.data,
                });
            }
        }
    }
}

/// One picture, with its time in ticks.
#[derive(Debug, PartialEq)]
pub struct Picture {
    /// How many bytes came before it since the last jump.
    pub from: u64,
    pub pts: i64,
    pub duration: Micros,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

impl Picture {
    /// As a packet of stream `index`, when the media starts at `base`.
    pub fn packet(self, index: usize, base: i64) -> Packet {
        let pts = micros(self.pts - base);
        Packet { stream: index, pts, dts: pts, duration: self.duration, keyframe: self.keyframe, data: self.data }
    }
}

/// Cuts a run of sound into frames.
#[derive(Default)]
pub struct Frames {
    /// Left over from the piece before: frames may straddle pieces.
    rest: Vec<u8>,
    /// What the last unit of TrueHD that told was like; most do not.
    known: Option<AudioFrame>,
}

impl Frames {
    pub fn clear(&mut self) {
        self.rest.clear();
        self.known = None;
    }

    /// Takes the next piece of stream `index`, whose first frame starts at
    /// `time`, and puts the frames that are whole into `out`.
    pub fn push(&mut self, piece: &[u8], codec: Codec, index: usize, time: Micros, out: &mut impl Extend<Packet>) {
        if codec == Codec::TrueHd {
            return self.push_truehd(piece, index, time, out);
        }
        let kept = self.rest.len();
        let mut data = std::mem::take(&mut self.rest);
        data.extend_from_slice(piece);
        let mut at = 0;
        // The time belongs to the first frame that starts in this piece.
        let mut now = time;
        while at < data.len() {
            let Some(h) = frame_header(&data[at..], codec) else {
                // Maybe a header whose end is in the next piece.
                if data.len() - at < LONGEST_HEADER {
                    break;
                }
                at += 1;
                continue;
            };
            let Some(frame) = data.get(at..at + h.size) else { break };
            let step = h.samples as i64 * 1_000_000 / h.rate as i64;
            let from_before = at < kept;
            let pts = if from_before { now - step } else { now };
            let body = if codec == Codec::Aac { &frame[h.header..] } else { frame };
            out.extend([Packet { stream: index, pts, dts: pts, duration: step, keyframe: true, data: body.to_vec() }]);
            if !from_before {
                now += step;
            }
            at += h.size;
        }
        self.rest = data.split_off(at.min(data.len()));
        if self.rest.len() > 16 << 10 {
            self.rest.clear();
        }
    }

    /// The same for TrueHD, whose units are so short that all of a piece make
    /// one packet.
    fn push_truehd(&mut self, piece: &[u8], index: usize, time: Micros, out: &mut impl Extend<Packet>) {
        // On discs the same stream has AC-3 in it, for older devices.
        if ac3(piece).is_some() {
            return;
        }
        let kept = self.rest.len();
        let mut data = std::mem::take(&mut self.rest);
        data.extend_from_slice(piece);
        let mut from = 0;
        if self.known.is_none() {
            // Units have no mark, but follow each other from one that does.
            let found = (0..data.len()).find_map(|at| Some((at, truehd(&data[at..])?)));
            let Some((at, unit)) = found else {
                self.rest = data.split_off(data.len().saturating_sub(32));
                return;
            };
            self.known = Some(unit);
            from = at;
        }
        let Some(known) = self.known else { return };
        let (mut at, mut units, mut before) = (from, 0, 0);
        while let Some(size) = truehd_size(&data[at..]) {
            if at + size > data.len() {
                break;
            }
            before += i64::from(at < kept);
            units += 1;
            at += size;
        }
        if data.len() - at > 1 && truehd_size(&data[at..]).is_none() {
            // Lost: nothing has a length of 0.
            self.known = None;
            at = data.len();
        }
        let lasts = |units: i64| units * known.samples as i64 * 1_000_000 / known.rate as i64;
        if units > 0 {
            let (pts, duration) = (time - lasts(before), lasts(units));
            let data = data[from..at].to_vec();
            out.extend([Packet { stream: index, pts, dts: pts, duration, keyframe: true, data }]);
        }
        self.rest = data.split_off(at);
    }
}

pub fn frame_header(b: &[u8], codec: Codec) -> Option<AudioFrame> {
    match codec {
        Codec::TrueHd => truehd(b),
        Codec::Aac => adts(b),
        Codec::Ac3 | Codec::Eac3 => ac3(b),
        Codec::Dts => dts(b),
        _ => mpeg_audio(b),
    }
}

pub fn find_frame(b: &[u8], codec: Codec) -> Option<AudioFrame> {
    (0..b.len()).find_map(|at| {
        let h = frame_header(&b[at..], codec)?;
        // Followed by another one, or by the end: not a chance match.
        let next = b.get(at + h.size..)?;
        // What follows a DTS frame may be the rest of DTS-HD; its mark is long
        // enough not to be a chance match either.
        (matches!(codec, Codec::Dts | Codec::TrueHd) || next.len() < 8 || frame_header(next, codec).is_some()).then_some(h)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sequence header for 720x576 at 25 frames a second, 16:9, MPEG-2.
    const HEAD: [u8; 22] = [
        0, 0, 1, 0xb3, 0x2d, 0x02, 0x40, 0x33, 0xff, 0xff, 0xe0, 0x18, 0, 0, 1, 0xb5, 0x14, 0x82, 0, 0x01, 0, 0,
    ];

    /// A picture of a kind (1 to 3): all of a frame (3) or a field (1, 2).
    fn picture(kind: u8, part: u8, again: bool) -> Vec<u8> {
        let mut p = vec![0, 0, 1, 0, 0, kind << 3, 0xff, 0xf8];
        p.extend([0, 0, 1, 0xb5, 0x8f, 0xff, 0xf0 | part, 0x80 | (again as u8) << 1, 0x80]);
        p.extend([0, 0, 1, 1, 9, 9, 9, kind]);
        p
    }

    fn times(out: &[Picture]) -> Vec<(i64, bool)> {
        out.iter().map(|p| (p.pts, p.keyframe)).collect()
    }

    #[test]
    fn a_header_says_what_the_pictures_are_like() {
        let h = mpeg2_header(&[&[9, 9][..], &HEAD].concat()).unwrap();
        assert_eq!((h.size.width, h.size.height, h.progressive), (720, 576, false));
        assert!((h.size.pixel_aspect - 64.0 / 45.0).abs() < 1e-3);
        assert_eq!(h.field, 1800 * PARTS);
        // Without the extension it is MPEG-1, whose pictures have no fields.
        let h = mpeg2_header(&HEAD[..12]).unwrap();
        assert!(h.progressive && (h.size.pixel_aspect - 1.0 / 0.7031).abs() < 1e-3);
        assert!(mpeg2_header(&HEAD[..7]).is_none());
        assert!(starts_intra(&[&HEAD[..], &picture(1, 3, false)].concat()) && !starts_intra(&picture(2, 3, false)));
    }

    #[test]
    fn pictures_are_shown_in_another_order_than_written() {
        // Written I P B B P, of which only the first has a time.
        let mut all = HEAD.to_vec();
        for kind in [1, 2, 3, 3, 2] {
            all.extend(picture(kind, 3, false));
        }
        let want = [(9000, true), (19800, false), (12600, false), (16200, false), (23400, false)];
        // However it is cut into pieces.
        for size in [1, 2, 3, 7, 1000] {
            let (mut p, mut out) = (Pictures::default(), Vec::new());
            for (i, piece) in all.chunks(size).enumerate() {
                p.push(piece, (i == 0).then_some(9000), &mut out);
            }
            p.finish(&mut out);
            assert_eq!(times(&out), want, "pieces of {size}");
            assert_eq!(out.iter().map(|p| p.data.len()).sum::<usize>(), all.len());
            assert!(out[0].data.starts_with(&HEAD));
        }
    }

    #[test]
    fn a_time_belongs_to_the_picture_that_starts_after_it() {
        let (mut p, mut out) = (Pictures::default(), Vec::new());
        let (i, b) = (picture(1, 3, false), picture(3, 3, false));
        // The second time comes while the first picture is still going on, and
        // pictures before the first that has a time get theirs from it.
        p.push(&[&HEAD[..], &i[..i.len() - 2]].concat(), None, &mut out);
        p.push(&[&i[i.len() - 2..], &b, &b, &picture(2, 3, false)].concat(), Some(50_000), &mut out);
        p.finish(&mut out);
        assert_eq!(times(&out), [(57_200, true), (50_000, false), (53_600, false), (60_800, false)]);
    }

    #[test]
    fn fields_are_put_together_and_shown_again() {
        let mut all = HEAD.to_vec();
        // A frame of two fields, the second referring to the first; then films
        // shown for three fields and two in turn.
        all.extend(picture(1, 1, false));
        all.extend(picture(2, 2, false));
        for again in [true, false, true, false] {
            all.extend(picture(2, 3, again));
        }
        let (mut p, mut out) = (Pictures::default(), Vec::new());
        p.push(&all, Some(0), &mut out);
        p.finish(&mut out);
        let all: Vec<_> = out.iter().map(|p| (p.pts, p.duration)).collect();
        assert_eq!(all, [(0, 40_000), (3600, 60_000), (9000, 40_000), (12600, 60_000), (18000, 40_000)]);
    }

    #[test]
    fn a_time_that_comes_late_holds_for_those_before() {
        let (mut p, mut out) = (Pictures::default(), Vec::new());
        // One that needs another comes first: it only counts for the time.
        let more = [&HEAD[..], &picture(2, 3, false), &picture(1, 3, false), &picture(2, 3, false)].concat();
        p.push(&more, None, &mut out);
        assert!(out.is_empty());
        p.push(&[picture(2, 3, false), picture(2, 3, false)].concat(), Some(9000), &mut out);
        p.finish(&mut out);
        assert_eq!(times(&out), [(1800, true), (5400, false), (9000, false), (12600, false)]);
        assert_eq!((out[0].from, out[1].from), (47, 72));
    }

    #[test]
    fn what_is_no_video_is_no_picture() {
        let (mut p, mut out) = (Pictures::default(), Vec::new());
        p.push(&[0, 0, 1, 5, 1, 2, 3], Some(5), &mut out);
        p.push(&[0, 0, 1, 0xb7, 0, 0, 1], None, &mut out);
        p.push(&[], None, &mut out);
        p.finish(&mut out);
        assert!(out.is_empty() && p.header.is_none());
    }
}
