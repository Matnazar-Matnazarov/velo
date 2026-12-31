//! Tells which pictures of an H.264 stream are interlaced. Decoders do not,
//! and that a stream may have such pictures does not mean that it does: many
//! films are marked that way.

use std::collections::VecDeque;

use velo_core::{Extradata, Interlacing, Micros, Packet, Result, StreamInfo, VideoDecoder, VideoFrame};

/// Pictures wait for others in a decoder, but never for this many.
const MOST: usize = 64;

/// A decoder whose pictures are marked.
struct Marked {
    decoder: Box<dyn VideoDecoder>,
    how: Interlacing,
    /// Size of the lengths before NAL units, or `None` for start codes.
    lengths: Option<usize>,
    /// Times of the interlaced pictures that are on their way.
    seen: VecDeque<Micros>,
}

/// `decoder` itself if the stream has no such pictures.
pub fn mark(decoder: Box<dyn VideoDecoder>, stream: &StreamInfo) -> Box<dyn VideoDecoder> {
    let Some(how) = stream.interlacing else { return decoder };
    let lengths = match &stream.extradata {
        Extradata::Avcc(r) => r.get(4).map(|b| (b & 3) as usize + 1),
        _ => None,
    };
    Box::new(Marked { decoder, how, lengths, seen: VecDeque::new() })
}

/// The first slice of a picture.
fn slice(data: &[u8], lengths: Option<usize>) -> Option<&[u8]> {
    let is_slice = |nal: &&[u8]| matches!(nal.first().map(|h| h & 0x1f), Some(1 | 2 | 5));
    let Some(n) = lengths else {
        let mut starts = data.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]);
        return starts.find_map(|(at, _)| Some(&data[at + 3..]).filter(is_slice));
    };
    let mut at = 0;
    loop {
        let len = data.get(at..at + n)?.iter().fold(0usize, |a, &b| a << 8 | b as usize);
        at += n;
        let nal = data.get(at..at.checked_add(len)?)?;
        if is_slice(&nal) {
            return Some(nal);
        }
        at += len;
    }
}

/// Whether the picture of this slice is a field, or a frame in which parts are
/// coded as fields.
fn is_interlaced(slice: &[u8], how: Interlacing) -> Option<bool> {
    // A 3 after two zeros is put in to keep start codes from appearing.
    let mut bytes = Vec::with_capacity(24);
    for (i, b) in slice.iter().enumerate().take(32).skip(1) {
        if !(*b == 3 && i > 2 && slice[i - 2..i] == [0, 0]) {
            bytes.push(*b);
        }
    }
    let mut bits = bytes.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1));
    // First macroblock, kind of slice and parameter set, as Exp-Golomb codes.
    for _ in 0..3 {
        let zeros = bits.by_ref().take_while(|b| *b == 0).count();
        if zeros > 0 {
            bits.nth(zeros - 1)?;
        }
    }
    bits.nth(how.number_bits as usize - 1 + if how.separate { 2 } else { 0 })?;
    Some(bits.next()? == 1 || how.mixed)
}

impl VideoDecoder for Marked {
    fn name(&self) -> &'static str {
        self.decoder.name()
    }

    fn send(&mut self, p: &Packet) -> Result<()> {
        if slice(&p.data, self.lengths).and_then(|s| is_interlaced(s, self.how)) == Some(true) {
            self.seen.push_back(p.pts);
            if self.seen.len() > MOST {
                self.seen.pop_front();
            }
        }
        self.decoder.send(p)
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        let mut f = self.decoder.receive()?;
        f.interlaced = self.seen.contains(&f.pts);
        // Pictures come out in the order of their times.
        self.seen.retain(|t| *t > f.pts);
        Some(f)
    }

    fn drain(&mut self) {
        self.decoder.drain();
    }

    fn reset(&mut self) {
        self.seen.clear();
        self.decoder.reset();
    }

    fn recycle(&mut self, f: VideoFrame) {
        self.decoder.recycle(f);
    }

    fn disposable(&self, p: &Packet) -> bool {
        self.decoder.disposable(p)
    }

    fn skip_before(&mut self, t: Micros) {
        self.decoder.skip_before(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_told_from_frames() {
        let how = Interlacing { mixed: false, number_bits: 4, separate: false };
        // 1 (first macroblock), 00111 (kind 6), 1 (set 0), 0010 (number), then
        // the flag: 1001 1110 010F ....
        let picture = |flag: u8| [0x65, 0b1001_1110, 0b0100_0000 | flag << 4, 0x80];
        assert_eq!(is_interlaced(&picture(1), how), Some(true));
        assert_eq!(is_interlaced(&picture(0), how), Some(false));
        assert_eq!(is_interlaced(&picture(0), Interlacing { mixed: true, ..how }), Some(true));
        assert_eq!(is_interlaced(&[0x65], how), None);
        // A number of 16 bits, all zero, with a 3 put in: 1 1 1 0 0000 | 0000
        // 0000 | (3) | 000F.
        let long = Interlacing { number_bits: 16, ..how };
        assert_eq!(is_interlaced(&[0x65, 0b1110_0000, 0, 0, 3, 0b0001_0000], long), Some(false));
        let longer = Interlacing { number_bits: 17, ..how };
        assert_eq!(is_interlaced(&[0x65, 0b1110_0000, 0, 0, 3, 0b0000_1000], longer), Some(false));
    }

    #[test]
    fn the_first_slice_is_found() {
        assert_eq!(slice(&[0, 0, 0, 1, 9, 0, 0, 0, 2, 0x65, 7], Some(4)), Some(&[0x65u8, 7][..]));
        assert_eq!(slice(&[0, 0, 1, 9, 0, 0, 0, 1, 0x41, 7], None), Some(&[0x41u8, 7][..]));
        assert_eq!(slice(&[0xff; 9], Some(4)), None);
        assert_eq!(slice(&[0, 0, 1], None), None);
    }
}
