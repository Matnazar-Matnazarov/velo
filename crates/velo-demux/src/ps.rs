//! MPEG program streams (`.mpg`, `.mpeg`, `.vob`): DVDs, older camcorders and
//! recordings. Like a transport stream it has no index, but its pieces are as
//! long as they like and say themselves what they hold.

use std::collections::VecDeque;
use std::ops::Range;

use velo_core::{Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, PcmFormat, Result, StreamInfo, StreamKind};

use crate::bits::start_code;
use crate::mpeg::{Frames, Picture, Pictures, Piecewise, STEP, find_frame, find_key, micros, mpeg2_header, stamps};
use crate::Source;

/// How much of the start is read to learn about the streams: at least and at
/// most. They are only known once something of them has come by.
const PROBE: Range<u64> = 2 << 20..16 << 20;
const READ: usize = 256 << 10;

/// Whether a file starts like this format, also on a Video CD.
pub fn is_program_stream(head: &[u8]) -> bool {
    head.starts_with(&[0, 0, 1, 0xba]) || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"CDXA"))
}

struct Track {
    /// Stream number, or that of the private stream in its lower byte.
    id: u16,
    codec: Codec,
    /// Samples that are not compressed: bits, rate and channels.
    plain: Option<(u16, u32, u16)>,
    frames: Frames,
    pictures: Pictures,
    last: Option<i64>,
}

/// A piece of one stream.
struct Piece {
    /// Where it starts in the file.
    from: u64,
    id: u16,
    pts: Option<i64>,
    /// Its data in the buffer.
    data: Range<usize>,
}

pub struct PsDemuxer {
    file: Source,
    len: u64,
    /// Read-ahead: `buf[at..]` is still to be used.
    buf: Vec<u8>,
    at: usize,
    /// File position of the end of `buf`.
    pos: u64,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    ready: VecDeque<Packet>,
    cut: Vec<Picture>,
    /// Timestamp that counts as the start of the media.
    base: i64,
    duration: Option<Micros>,
}

impl PsDemuxer {
    pub fn open(file: Source) -> Result<Self> {
        let len = file.size()?;
        let mut d = Self {
            file,
            len,
            buf: Vec::new(),
            at: 0,
            pos: 0,
            streams: Vec::new(),
            tracks: Vec::new(),
            ready: VecDeque::new(),
            cut: Vec::new(),
            base: 0,
            duration: None,
        };
        d.learn()?;
        if !d.file.is_endless() {
            d.duration = d.find_end()?.map(|end| micros(end - d.base)).filter(|d| *d > 0);
        }
        d.go(0)?;
        Ok(d)
    }

    fn go(&mut self, to: u64) -> Result<()> {
        self.pos = to;
        self.buf.clear();
        self.at = 0;
        self.ready.clear();
        self.cut.clear();
        for t in &mut self.tracks {
            t.frames.clear();
            t.pictures.clear();
            t.last = None;
        }
        Ok(())
    }

    /// Position of what is read next.
    fn here(&self) -> u64 {
        self.pos - (self.buf.len() - self.at) as u64
    }

    /// Makes `n` bytes available if the file has them.
    fn fill(&mut self, n: usize) -> Result<bool> {
        if self.buf.len() - self.at < n {
            self.buf.drain(..self.at);
            self.at = 0;
            let old = self.buf.len();
            self.buf.resize(old + READ.max(n), 0);
            let got = self.file.read_at(&mut self.buf[old..], self.pos)?;
            self.buf.truncate(old + got);
            self.pos += got as u64;
        }
        Ok(self.buf.len() - self.at >= n)
    }

    /// The next piece of sound or pictures.
    fn next_piece(&mut self) -> Result<Option<Piece>> {
        loop {
            if !self.fill(14)? {
                return Ok(None);
            }
            let b = &self.buf[self.at..];
            // Start codes this high appear nowhere else.
            if b[..3] != [0, 0, 1] || b[3] < 0xb9 {
                let next = start_code(b, 1).map(|at| at - 3);
                // The last bytes may be the start of one.
                self.at += next.unwrap_or(b.len() - 3).max(1);
                continue;
            }
            let size = match b[3] {
                0xb9 => 4,
                // A pack: a clock, in the form of MPEG-2 or MPEG-1.
                0xba if b[4] >> 6 == 1 => 14 + (b[13] & 7) as usize,
                0xba => 12,
                _ => 6 + u16::from_be_bytes([b[4], b[5]]) as usize,
            };
            let kind = b[3];
            let from = self.here();
            // Cut off at the end of the file; what is there is still good.
            self.fill(size)?;
            let b = &self.buf[self.at..(self.at + size).min(self.buf.len())];
            let found = matches!(kind, 0xbd | 0xc0..=0xef).then(|| contents(b)).flatten();
            let start = self.at;
            self.at += b.len();
            if let Some((sub, pts, data)) = found {
                let id = (kind as u16) << 8 | sub as u16;
                return Ok(Some(Piece { from, id, pts, data: start + data..self.at }));
            }
        }
    }

    /// Reads the start: which streams there are and what they are like.
    fn learn(&mut self) -> Result<()> {
        self.go(0)?;
        let mut firsts: Vec<Option<i64>> = Vec::new();
        while self.here() < PROBE.end {
            let all = self.streams.iter().all(|s| s.codec != Codec::Unknown);
            if self.here() >= PROBE.start && all && !self.streams.is_empty() {
                break;
            }
            let Some(p) = self.next_piece()? else { break };
            let i = self.tracks.iter().position(|t| t.id == p.id).unwrap_or_else(|| {
                self.tracks.push(Track {
                    id: p.id,
                    codec: Codec::Unknown,
                    plain: None,
                    frames: Frames::default(),
                    pictures: Pictures::default(),
                    last: None,
                });
                self.streams.push(StreamInfo {
                    index: self.streams.len(),
                    kind: if p.id >> 8 >= 0xe0 { StreamKind::Video } else { StreamKind::Audio },
                    codec: Codec::Unknown,
                    extradata: Extradata::None,
                    width: 0,
                    height: 0,
                    sample_rate: 0,
                    channels: 0,
                    language: None,
                    title: None,
                    default: false,
                    rotation: 0,
                    pixel_aspect: 1.0,
                    codes: Codes::default(),
                    interlacing: None,
                });
                firsts.push(None);
                self.streams.len() - 1
            });
            if let Some(pts) = p.pts {
                let f = firsts[i].get_or_insert(pts);
                *f = pts.min(*f);
            }
            if self.streams[i].codec == Codec::Unknown {
                look(&self.buf[p.data], &mut self.streams[i], &mut self.tracks[i]);
            }
        }
        // Pictures first, as in other containers; then by number.
        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        order.sort_by_key(|&i| (self.streams[i].kind != StreamKind::Video, self.tracks[i].id));
        self.base = firsts.iter().flatten().copied().min().unwrap_or(0);
        self.streams = order.iter().map(|&i| self.streams[i].clone()).collect();
        self.tracks.sort_by_key(|t| (t.id >> 8 < 0xe0, t.id));
        for (i, s) in self.streams.iter_mut().enumerate() {
            s.index = i;
        }
        if self.streams.is_empty() {
            return Err(Error::Unsupported("no streams in this program stream".into()));
        }
        Ok(())
    }

    /// The last timestamp in the file, and the time what it is for lasts.
    fn find_end(&mut self) -> Result<Option<i64>> {
        let frame = self.tracks.first().map_or(0, |t| t.pictures.frame() * 9 / 100);
        for back in [1u64 << 20, 8 << 20, 64 << 20] {
            self.go(self.len.saturating_sub(back))?;
            let mut last = None;
            while let Some(p) = self.next_piece()? {
                if self.tracks.iter().any(|t| t.id == p.id) {
                    last = last.max(p.pts);
                }
            }
            if last.is_some() || back >= self.len {
                return Ok(last.map(|t| t + frame));
            }
        }
        Ok(None)
    }

    /// Takes a piece apart into packets.
    fn queue(&mut self, p: Piece) {
        let Some(i) = self.tracks.iter().position(|t| t.id == p.id) else { return };
        let (t, base) = (&mut self.tracks[i], self.base);
        let data = &self.buf[p.data];
        if t.codec == Codec::Mpeg2 {
            t.pictures.push(data, p.pts, &mut self.cut);
            self.ready.extend(self.cut.drain(..).map(|p| p.packet(i, base)));
            return;
        }
        let Some(pts) = p.pts.or(t.last) else { return };
        t.last = Some(pts);
        let time = micros(pts - base);
        match (t.codec, t.plain) {
            (Codec::Pcm, Some((bits, rate, channels))) => {
                let data = samples(data, bits, channels as usize);
                let bytes = if bits == 16 { 2 } else { 3 } * channels as i64;
                let duration = data.len() as i64 / bytes * 1_000_000 / rate as i64;
                t.last = Some(pts + duration * 9 / 100);
                self.ready.push_back(Packet { stream: i, pts: time, dts: time, duration, keyframe: true, data });
            }
            (Codec::Unknown, _) => {}
            _ => t.frames.push(data, t.codec, i, time, &mut self.ready),
        }
    }
}

/// What a piece holds, its header read: the number within a private stream,
/// its time, and where its data starts.
fn contents(b: &[u8]) -> Option<(u8, Option<i64>, usize)> {
    let first = *b.get(6)?;
    let (pts, mut at) = if first >> 6 == 2 {
        // Scrambled.
        if first & 0x30 != 0 {
            return None;
        }
        let (pts, _) = stamps(b, *b.get(7)? >> 6, 9);
        (pts, 9 + *b.get(8)? as usize)
    } else {
        // MPEG-1: padding, the size of a buffer, times.
        let mut at = 6 + b[6..].iter().take(16).take_while(|v| **v == 0xff).count();
        if *b.get(at)? >> 6 == 1 {
            at += 2;
        }
        let has = *b.get(at)? >> 4;
        let (pts, _) = stamps(b, has, at);
        (pts, at + match has { 2 => 5, 3 => 10, _ => 1 })
    };
    let mut sub = 0;
    if b[3] == 0xbd {
        sub = *b.get(at)?;
        at += match sub {
            // AC-3 by itself, not as on a DVD.
            0x0b if b.get(at + 1) == Some(&0x77) => 0,
            // How many frames start here, and where the first does.
            0x80..=0x8f | 0xc0..=0xcf => 4,
            // Samples. What they are like is still needed.
            0xa0..=0xaf => 4,
            // Subtitles of DVDs are pictures; the rest is for menus.
            _ => return None,
        };
    }
    (at < b.len()).then_some((sub, pts, at))
}

/// Finds out from its data what a stream is like.
fn look(data: &[u8], s: &mut StreamInfo, t: &mut Track) {
    if s.kind == StreamKind::Video {
        let Some(h) = mpeg2_header(data) else { return };
        t.pictures.set_header(h);
        (s.codec, s.width, s.height) = (Codec::Mpeg2, h.size.width, h.size.height);
        (s.pixel_aspect, s.codes) = (h.size.pixel_aspect, h.size.codes);
    } else if t.id >> 8 == 0xbd && t.id & 0xf0 == 0xa0 {
        let Some(&[_, how, _]) = data.first_chunk::<3>() else { return };
        let bits = [16, 20, 24, 0][how as usize >> 6];
        if bits == 0 {
            return;
        }
        let rate = [48_000, 96_000, 44_100, 32_000][how as usize >> 4 & 3];
        let channels = (how & 7) as u16 + 1;
        t.plain = Some((bits, rate, channels));
        (s.codec, s.sample_rate, s.channels) = (Codec::Pcm, rate, channels);
        let bits = if bits == 16 { 16 } else { 24 };
        s.extradata = Extradata::Pcm(PcmFormat { bits, big_endian: true, float: false, signed: true });
    } else {
        let codecs: &[Codec] = match t.id {
            0xbd88..=0xbd8f => &[Codec::Dts],
            0xbd00..=0xbdff => &[Codec::Ac3],
            _ => &[Codec::Mp3, Codec::Aac],
        };
        for &codec in codecs {
            let Some(h) = find_frame(data, codec) else { continue };
            (s.sample_rate, s.channels) = (h.rate, h.channels);
            s.codec = match codec {
                Codec::Mp3 if h.layer == 2 => Codec::Mp2,
                Codec::Ac3 if h.layer > 10 => Codec::Eac3,
                c => c,
            };
            if codec == Codec::Aac {
                s.extradata = Extradata::AudioSpecificConfig(h.config.to_vec());
            }
            break;
        }
    }
    t.codec = s.codec;
}

/// The samples of a DVD as others write them. Those with more than 16 bits
/// come in twos: the upper 16 bits of all channels, then what is left of them.
fn samples(b: &[u8], bits: u16, channels: usize) -> Vec<u8> {
    // Three bytes say what they are like.
    let b = b.get(3..).unwrap_or(&[]);
    let n = 2 * channels;
    let rest = match bits {
        16 => return b.to_vec(),
        20 => n / 2,
        _ => n,
    };
    let mut out = Vec::with_capacity(b.len() * 6 / 5);
    for both in b.chunks_exact(2 * n + rest) {
        let (upper, lower) = both.split_at(2 * n);
        for (i, u) in upper.as_chunks::<2>().0.iter().enumerate() {
            let low = match bits {
                20 if i % 2 == 0 => lower[i / 2] & 0xf0,
                20 => lower[i / 2] << 4,
                _ => lower[i],
            };
            out.extend([u[0], u[1], low]);
        }
    }
    out
}

impl Piecewise for PsDemuxer {
    fn time_after(&mut self, pos: u64) -> Result<Option<Micros>> {
        self.go(pos)?;
        while self.here() < pos + PROBE.end {
            let Some(p) = self.next_piece()? else { return Ok(None) };
            if let Some(pts) = p.pts.filter(|_| p.id == self.tracks[0].id) {
                return Ok(Some(micros(pts - self.base)));
            }
        }
        Ok(None)
    }

    fn last_key(&mut self, from: u64, end: u64, to: Micros) -> Result<Option<(u64, Micros)>> {
        self.go(from)?;
        let video = self.streams[0].kind == StreamKind::Video;
        let mut best = None;
        // Where the pieces start, in the file and in the run of pictures.
        let (mut pieces, mut run) = (Vec::new(), 0);
        let mut found = Vec::new();
        // The time of a picture is known only when the next ones are there.
        while self.here() < end + STEP {
            let Some(p) = self.next_piece()? else { break };
            if p.id != self.tracks[0].id {
                continue;
            }
            if !video {
                let time = p.pts.map(|t| micros(t - self.base)).filter(|t| *t <= to && p.from < end);
                best = time.map(|t| (p.from, t)).or(best);
                continue;
            }
            pieces.push((run, p.from));
            run += p.data.len() as u64;
            self.tracks[0].pictures.push(&self.buf[p.data], p.pts, &mut found);
            for picture in found.drain(..).filter(|p| p.keyframe) {
                let at = pieces[pieces.partition_point(|p| p.0 <= picture.from) - 1].1;
                if at >= end {
                    return Ok(best);
                }
                let time = micros(picture.pts - self.base);
                if time <= to {
                    best = Some((at, time));
                }
            }
        }
        self.tracks[0].pictures.finish(&mut found);
        for picture in found.iter().filter(|p| p.keyframe) {
            let at = pieces[pieces.partition_point(|p| p.0 <= picture.from) - 1].1;
            let time = micros(picture.pts - self.base);
            if time <= to && at < end {
                best = Some((at, time));
            }
        }
        Ok(best)
    }
}

impl Demuxer for PsDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn duration(&self) -> Option<Micros> {
        self.duration
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.ready.pop_front() {
                return Ok(Some(p));
            }
            let Some(piece) = self.next_piece()? else {
                // Pictures wait for what is shown before them.
                for i in 0..self.tracks.len() {
                    self.tracks[i].pictures.finish(&mut self.cut);
                    self.ready.extend(self.cut.drain(..).map(|p| p.packet(i, self.base)));
                }
                return Ok(self.ready.pop_front());
            };
            self.queue(piece);
        }
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        if self.file.is_endless() {
            return Err(Error::Unsupported("a stream without an end has no places to go to".into()));
        }
        let (pos, time) = find_key(self, 0, self.len, to)?;
        self.go(pos)?;
        Ok(time)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_of_both_kinds() {
        let mut two = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 5, 0xbf, 0x21, 7, 7];
        assert_eq!(contents(&two), Some((0, Some(90_000), 14)));
        two[6] = 0xb0;
        assert_eq!(contents(&two), None, "scrambled");
        let one = [0, 0, 1, 0xc0, 0, 0, 0xff, 0xff, 0x40, 0x20, 0x21, 0, 5, 0xbf, 0x21, 7];
        assert_eq!(contents(&one), Some((0, Some(90_000), 15)));
        let none = [0, 0, 1, 0xc0, 0, 0, 0xff, 0x0f, 7];
        assert_eq!(contents(&none), Some((0, None, 8)));
        for n in 0..one.len() {
            contents(&one[..n]);
            contents(&two[..n]);
        }
    }

    #[test]
    fn samples_of_more_than_16_bits() {
        let about = [0u8; 3];
        // Two samples each of left and right.
        let b = [&about[..], &[1, 2, 3, 4, 5, 6, 7, 8, 0xa1, 0xb2, 0xc3, 0xd4]].concat();
        assert_eq!(samples(&b, 24, 2), [1, 2, 0xa1, 3, 4, 0xb2, 5, 6, 0xc3, 7, 8, 0xd4]);
        let b = [&about[..], &[1, 2, 3, 4, 5, 6, 7, 8, 0xab, 0xcd]].concat();
        assert_eq!(samples(&b, 20, 2), [1, 2, 0xa0, 3, 4, 0xb0, 5, 6, 0xc0, 7, 8, 0xd0]);
        assert_eq!(samples(&b[..7], 16, 2), [1, 2, 3, 4]);
    }
}
