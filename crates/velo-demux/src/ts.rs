//! MPEG transport streams (`.ts`, `.m2ts`): recordings, broadcasts, cameras.
//!
//! The format has no index and no header: a file is a run of 188-byte packets,
//! each belonging to one numbered stream. What the streams are, how long the
//! file is and where its keyframes are has to be found by looking.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use velo_core::{Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};

use crate::bits::{ac3, adts, dts, h264_size, hevc_size, mpeg_audio, nal_units};

const SYNC: u8 = 0x47;
const CELL: usize = 188;
/// How much of the start is read to learn about the streams.
const PROBE: u64 = 12 << 20;
/// How much is searched for a keyframe before looking further back.
const STEP: u64 = 2 << 20;
/// Largest picture kept; more than this means a damaged stream.
const MAX_UNIT: usize = 32 << 20;
/// Bytes needed to tell whether a sound frame starts, at most.
const LONGEST_HEADER: usize = 12;
/// Stands for a stream whose kind the tables do not give, until its data does.
const GUESS: Codec = Codec::Pcm;
/// Timestamps count in 90 kHz and start over after 33 bits (26.5 hours).
const WRAP: i64 = 1 << 33;

fn micros(ticks: i64) -> Micros {
    (ticks as i128 * 100 / 9) as Micros
}

/// `raw` moved by whole turns of the counter to lie closest to `near`.
fn unwrap(raw: i64, near: i64) -> i64 {
    raw + (near - raw + WRAP / 2).div_euclid(WRAP) * WRAP
}

/// Where cells start and how far apart they are: 188 bytes, 192 with the
/// timestamps of `.m2ts`, 204 with error correction.
pub fn layout(head: &[u8]) -> Option<(usize, usize)> {
    [188, 192, 204].into_iter().find_map(|stride| {
        (0..stride).find_map(|at| {
            let cells = (head.len().saturating_sub(at)).div_ceil(stride).min(8);
            // Few cells happen to match in other files, so want several.
            (cells >= 4 && (0..cells).all(|i| head[at + i * stride] == SYNC)).then_some((at, stride))
        })
    })
}

/// One 188-byte cell.
struct Cell<'a> {
    pid: u16,
    /// A new unit begins here.
    start: bool,
    /// The multiplexer says decoding can start here.
    entry: bool,
    payload: &'a [u8],
}

fn cell(b: &[u8]) -> Option<Cell<'_>> {
    // Damaged (the error bit) and scrambled cells are of no use.
    if b.len() < CELL || b[0] != SYNC || b[1] & 0x80 != 0 || b[3] & 0xc0 != 0 {
        return None;
    }
    let mut at = 4;
    let mut entry = false;
    if b[3] & 0x20 != 0 {
        let n = b[4] as usize;
        entry = n > 0 && b[5] & 0x40 != 0;
        at = 5 + n;
    }
    let payload = if b[3] & 0x10 != 0 { b.get(at..CELL).unwrap_or(&[]) } else { &[] };
    Some(Cell { pid: u16::from_be_bytes([b[1] & 0x1f, b[2]]), start: b[1] & 0x40 != 0, entry, payload })
}

/// The table in the payload of a cell that starts one, without its checksum.
fn section(payload: &[u8], id: u8) -> Option<&[u8]> {
    let s = payload.get(1 + *payload.first()? as usize..)?;
    if *s.first()? != id {
        return None;
    }
    let n = (u16::from_be_bytes([*s.get(1)?, *s.get(2)?]) & 0xfff) as usize;
    // Cut off at the end of the cell when longer; what is there is still good.
    s.get(..(3 + n).saturating_sub(4).min(s.len()))
}

struct PesHeader {
    pts: Option<i64>,
    dts: Option<i64>,
    /// Offset of the data.
    data: usize,
}

fn pes_header(b: &[u8]) -> Option<PesHeader> {
    if b.len() < 9 || b[..3] != [0, 0, 1] {
        return None;
    }
    let stamp = |at: usize| -> Option<i64> {
        let b = b.get(at..at + 5)?;
        Some((b[0] as i64 >> 1 & 7) << 30 | (b[1] as i64) << 22 | (b[2] as i64 >> 1) << 15 | (b[3] as i64) << 7 | b[4] as i64 >> 1)
    };
    let pts = if b[7] & 0x80 != 0 { stamp(9) } else { None };
    let dts = if b[7] & 0xc0 == 0xc0 { stamp(14) } else { pts };
    Some(PesHeader { pts, dts, data: 9 + b[8] as usize })
}

/// Collects the cells of one stream into units.
struct Track {
    pid: u16,
    index: usize,
    codec: Codec,
    unit: Vec<u8>,
    entry: bool,
    /// Whether the start of `unit` has been seen.
    open: bool,
    /// Last timestamp, unwrapped.
    last: Option<i64>,
    /// Sound left over from the unit before: frames may straddle units.
    rest: Vec<u8>,
}

pub struct TsDemuxer {
    file: File,
    len: u64,
    first: u64,
    stride: usize,
    /// Read-ahead: `buf[at..]` is still to be used.
    buf: Vec<u8>,
    at: usize,
    /// File position of the end of `buf`.
    pos: u64,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    ready: VecDeque<Packet>,
    /// Timestamp that counts as the start of the media.
    base: i64,
    duration: Option<Micros>,
    /// Time between pictures.
    frame: Micros,
    ended: bool,
}

impl TsDemuxer {
    pub fn open(mut file: File) -> Result<Self> {
        let len = file.metadata()?.len();
        let mut head = vec![0; 204 * 9];
        let n = read_full(&mut file, &mut head)?;
        let (first, stride) = layout(&head[..n]).ok_or_else(|| Error::Malformed("no transport stream cells".into()))?;
        let mut d = Self {
            file,
            len,
            first: first as u64,
            stride,
            buf: Vec::new(),
            at: 0,
            pos: 0,
            streams: Vec::new(),
            tracks: Vec::new(),
            ready: VecDeque::new(),
            base: 0,
            duration: None,
            frame: 0,
            ended: false,
        };
        d.find_streams()?;
        d.learn()?;
        d.duration = d.find_end()?.map(|end| micros(end - d.base).max(0) + d.frame);
        d.go(d.first)?;
        Ok(d)
    }

    /// What to take for near after a jump: times lie after the start by up to
    /// 26 hours, and hardly ever before it.
    fn anywhere(&self) -> i64 {
        self.base + WRAP / 2 - 10 * 90_000
    }

    fn go(&mut self, to: u64) -> Result<()> {
        self.file.seek(SeekFrom::Start(to))?;
        self.pos = to;
        self.buf.clear();
        self.at = 0;
        self.ended = false;
        self.ready.clear();
        for t in &mut self.tracks {
            t.unit.clear();
            t.rest.clear();
            (t.open, t.entry, t.last) = (false, false, None);
        }
        Ok(())
    }

    /// Position of the next cell to be read.
    fn here(&self) -> u64 {
        self.pos - (self.buf.len() - self.at) as u64
    }

    /// Makes the next cell available and returns where it is in `buf`.
    fn next_cell(&mut self) -> Result<Option<usize>> {
        loop {
            if self.buf.len() - self.at < CELL {
                self.buf.drain(..self.at);
                self.at = 0;
                let old = self.buf.len();
                self.buf.resize(old + (self.stride * 1024), 0);
                let n = read_full(&mut self.file, &mut self.buf[old..])?;
                self.buf.truncate(old + n);
                self.pos += n as u64;
                if self.buf.len() < CELL {
                    return Ok(None);
                }
            }
            let at = self.at;
            if self.buf[at] == SYNC {
                self.at = (at + self.stride).min(self.buf.len());
                return Ok(Some(at));
            }
            // Lost step: go on where cells follow each other again.
            let skip = self.buf[at + 1..].iter().position(|&b| b == SYNC).map_or(self.buf.len() - at, |i| i + 1);
            let next = at + skip;
            let good = self.buf.get(next + self.stride).is_none_or(|&b| b == SYNC);
            self.at = if good { next } else { (next + 1).min(self.buf.len()) };
        }
    }

    fn find_streams(&mut self) -> Result<()> {
        self.go(self.first)?;
        let mut table = None;
        while self.here() < self.first + PROBE {
            let Some(at) = self.next_cell()? else { break };
            let Some(c) = cell(&self.buf[at..at + CELL]) else { continue };
            if !c.start {
                continue;
            }
            if c.pid == 0 {
                // Programs: number and the stream that describes it. Number 0
                // is about the network.
                table = section(c.payload, 0).and_then(|s| {
                    s.get(8..)?.as_chunks::<4>().0.iter().find(|p| p[..2] != [0, 0]).map(|p| u16::from_be_bytes([p[2] & 0x1f, p[3]]))
                });
            } else if Some(c.pid) == table
                && let Some(s) = section(c.payload, 2)
            {
                let found = streams_of(s);
                for (index, (pid, kind, codec, language)) in found.into_iter().enumerate() {
                    self.streams.push(StreamInfo {
                        index,
                        kind,
                        codec,
                        extradata: Extradata::None,
                        width: 0,
                        height: 0,
                        sample_rate: 0,
                        channels: 0,
                        language,
                        title: None,
                        default: false,
                        rotation: 0,
                        pixel_aspect: 1.0,
                        codes: Codes::default(),
                    });
                    self.tracks.push(Track { pid, index, codec, unit: Vec::new(), entry: false, open: false, last: None, rest: Vec::new() });
                }
                break;
            }
        }
        if self.streams.is_empty() { Err(Error::Unsupported("no streams in this transport stream".into())) } else { Ok(()) }
    }

    /// Reads the start for picture size, sound format and the first times.
    fn learn(&mut self) -> Result<()> {
        self.go(self.first)?;
        let mut times: Vec<i64> = Vec::new();
        let mut firsts = vec![None; self.streams.len()];
        while self.here() < self.first + PROBE {
            let Some((i, unit, pts, _, _)) = self.next_unit()? else { break };
            let s = &mut self.streams[i];
            if s.codec == GUESS {
                let Some(c) = [Codec::Aac, Codec::Mp3, Codec::Ac3, Codec::Dts].into_iter().find(|&c| is_run_of(&unit, c)) else { continue };
                s.codec = c;
                self.tracks[i].codec = c;
            }
            if let Some(p) = pts {
                let f = firsts[i].get_or_insert(p);
                *f = p.min(*f);
                if s.kind == StreamKind::Video {
                    times.push(p);
                }
            }
            match s.codec {
                Codec::H264 | Codec::Hevc if s.width == 0 => {
                    let size = if s.codec == Codec::H264 { h264_size } else { hevc_size };
                    if let Some(v) = nal_units(&unit).find_map(size) {
                        (s.width, s.height, s.pixel_aspect, s.codes) = (v.width, v.height, v.pixel_aspect, v.codes);
                    }
                }
                Codec::Aac if s.sample_rate == 0 => {
                    if let Some(h) = find_frame(&unit, Codec::Aac) {
                        (s.sample_rate, s.channels) = (h.rate, h.channels);
                        s.extradata = Extradata::AudioSpecificConfig(h.config.to_vec());
                    }
                }
                Codec::Mp3 if s.sample_rate == 0 => {
                    if let Some(h) = find_frame(&unit, Codec::Mp3) {
                        (s.sample_rate, s.channels) = (h.rate, h.channels);
                        // The tables do not tell the layers apart.
                        s.codec = if h.layer == 2 { Codec::Mp2 } else { Codec::Mp3 };
                    }
                }
                Codec::Ac3 | Codec::Eac3 | Codec::Dts if s.sample_rate == 0 => {
                    if let Some(h) = find_frame(&unit, s.codec) {
                        (s.sample_rate, s.channels) = (h.rate, h.channels);
                        if s.codec != Codec::Dts {
                            s.codec = if h.layer > 10 { Codec::Eac3 } else { Codec::Ac3 };
                        }
                    }
                }
                _ => {}
            }
            let known = self.streams.iter().zip(&firsts).all(|(s, f)| match s.codec {
                Codec::H264 | Codec::Hevc => s.width != 0 && f.is_some(),
                Codec::Aac | Codec::Mp2 | Codec::Mp3 | Codec::Ac3 | Codec::Eac3 | Codec::Dts => {
                    s.sample_rate != 0 && f.is_some()
                }
                GUESS => false,
                _ => true,
            });
            if known && times.len() > 24 {
                break;
            }
        }
        // What gave no hint of being sound is something else.
        self.streams.retain(|s| s.codec != GUESS);
        self.tracks.retain(|t| t.codec != GUESS);
        for (i, (s, t)) in self.streams.iter_mut().zip(&mut self.tracks).enumerate() {
            (s.index, t.index) = (i, i);
            // Announced, but nothing like it is there: DTS Express, for one.
            if matches!(s.codec, Codec::Ac3 | Codec::Eac3 | Codec::Dts) && s.sample_rate == 0 {
                (s.codec, t.codec) = (Codec::Unknown, Codec::Unknown);
            }
        }
        self.base = firsts.iter().flatten().copied().min().unwrap_or(0);
        times.sort_unstable();
        // The usual step: pictures may be missing, never too close.
        let mut steps: Vec<i64> = times.windows(2).map(|w| w[1] - w[0]).filter(|&d| d > 0).collect();
        steps.sort_unstable();
        self.frame = steps.get(steps.len() / 2).map_or(0, |&d| micros(d));
        Ok(())
    }

    /// The last timestamp in the file.
    fn find_end(&mut self) -> Result<Option<i64>> {
        for back in [1u64 << 20, 8 << 20, 64 << 20] {
            self.go(self.cell_at(self.len.saturating_sub(back)))?;
            let mut last = None;
            while let Some(at) = self.next_cell()? {
                if let Some((_, h)) = self.unit_start(at)
                    && let Some(p) = h.pts
                {
                    let p = unwrap(p, last.unwrap_or(self.anywhere()));
                    last = last.max(Some(p));
                }
            }
            if last.is_some() || back >= self.len {
                return Ok(last);
            }
        }
        Ok(None)
    }

    /// First cell boundary at or before `pos`.
    fn cell_at(&self, pos: u64) -> u64 {
        let stride = self.stride as u64;
        self.first + pos.saturating_sub(self.first) / stride * stride
    }

    /// The track and header of the unit starting in the cell at `buf[at]`.
    fn unit_start(&self, at: usize) -> Option<(usize, PesHeader)> {
        let c = cell(&self.buf[at..at + CELL])?;
        if !c.start {
            return None;
        }
        let i = self.tracks.iter().position(|t| t.pid == c.pid)?;
        Some((i, pes_header(c.payload)?))
    }

    /// The next complete unit: stream, data, pts, dts and whether the
    /// multiplexer marks it as an entry point.
    #[allow(clippy::type_complexity)]
    fn next_unit(&mut self) -> Result<Option<(usize, Vec<u8>, Option<i64>, Option<i64>, bool)>> {
        loop {
            let Some(at) = self.next_cell()? else {
                self.ended = true;
                // What was being collected when the file ended.
                let i = self.tracks.iter().position(|t| t.open);
                let Some(i) = i else { return Ok(None) };
                if let Some(u) = self.finish(i) {
                    return Ok(Some(u));
                }
                continue;
            };
            let Some(c) = cell(&self.buf[at..at + CELL]) else { continue };
            let Some(i) = self.tracks.iter().position(|t| t.pid == c.pid) else { continue };
            let t = &mut self.tracks[i];
            if !c.start {
                if t.open && t.unit.len() < MAX_UNIT {
                    t.unit.extend_from_slice(c.payload);
                }
                continue;
            }
            let (payload, entry) = (c.payload.to_vec(), c.entry);
            let done = if t.open { self.finish(i) } else { None };
            let t = &mut self.tracks[i];
            (t.unit, t.open, t.entry) = (payload, true, entry);
            if done.is_some() {
                return Ok(done);
            }
        }
    }

    #[allow(clippy::type_complexity)]
    fn finish(&mut self, i: usize) -> Option<(usize, Vec<u8>, Option<i64>, Option<i64>, bool)> {
        let (base, anywhere) = (self.base, self.anywhere());
        let t = &mut self.tracks[i];
        t.open = false;
        let mut unit = std::mem::take(&mut t.unit);
        let h = pes_header(&unit)?;
        if h.data >= unit.len() {
            return None;
        }
        // A length of 0 means "until the next one"; else cut off the padding.
        let n = u16::from_be_bytes([unit[4], unit[5]]) as usize;
        if n > 0 {
            unit.truncate((6 + n).max(h.data));
        }
        unit.drain(..h.data);
        // Before the start is known, times are taken as they are.
        let near = t.last.unwrap_or(anywhere);
        let first = t.last.is_none() && base == 0;
        let fix = |v: i64| if first { v } else { unwrap(v, near) };
        let dts = h.dts.map(fix);
        let pts = h.pts.map(|p| dts.map_or_else(|| fix(p), |d| unwrap(p, d)));
        t.last = dts.or(t.last);
        Some((t.index, unit, pts, dts, t.entry))
    }

    /// Splits a unit into packets.
    fn queue(&mut self, i: usize, unit: Vec<u8>, pts: Option<i64>, dts: Option<i64>, entry: bool) {
        let base = self.base;
        let t = &mut self.tracks[i];
        let time = |v: i64| micros(v - base);
        match t.codec {
            Codec::H264 | Codec::Hevc => {
                // Without a time it cannot be shown in its place.
                let Some(pts) = pts.or(t.last).map(time) else { return };
                let keyframe = entry || is_key(&unit, t.codec);
                self.ready.push_back(Packet { stream: i, pts, dts: dts.map_or(pts, time), duration: self.frame, keyframe, data: unit });
            }
            Codec::Aac | Codec::Mp3 | Codec::Ac3 | Codec::Eac3 | Codec::Dts => {
                let Some(pts) = pts.or(t.last) else { return };
                let kept = t.rest.len();
                let mut data = std::mem::take(&mut t.rest);
                data.extend_from_slice(&unit);
                let mut at = 0;
                // The time belongs to the first frame that starts in this unit.
                let mut now = time(pts);
                while at < data.len() {
                    let Some(h) = frame_header(&data[at..], t.codec) else {
                        // Maybe a header whose end is in the next unit.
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
                    let body = if t.codec == Codec::Aac { &frame[h.header..] } else { frame };
                    self.ready.push_back(Packet { stream: i, pts, dts: pts, duration: step, keyframe: true, data: body.to_vec() });
                    if !from_before {
                        now += step;
                    }
                    at += h.size;
                }
                t.rest = data.split_off(at.min(data.len()));
                if t.rest.len() > 16 << 10 {
                    t.rest.clear();
                }
            }
            _ => {}
        }
    }

    /// Time of the first unit of `track` starting at or after `pos`.
    fn time_after(&mut self, pos: u64, track: usize) -> Result<Option<Micros>> {
        self.go(self.cell_at(pos))?;
        while self.here() < pos + PROBE {
            let Some(at) = self.next_cell()? else { return Ok(None) };
            if let Some((i, h)) = self.unit_start(at)
                && i == track
                && let Some(p) = h.pts
            {
                return Ok(Some(micros(unwrap(p, self.anywhere()) - self.base)));
            }
        }
        Ok(None)
    }

    /// The last entry point of `track` not after `to` that starts between
    /// `from` and `end`: its position and time.
    fn last_key(&mut self, from: u64, end: u64, track: usize, to: Micros) -> Result<Option<(u64, Micros)>> {
        self.go(self.cell_at(from))?;
        let video = is_video(self.tracks[track].codec);
        let mut best = None;
        // Where the unit being collected starts, and the one before it.
        let mut starts = VecDeque::new();
        loop {
            let here = self.here();
            // One unit past the end, to complete the last that starts before it.
            if here >= end + STEP || (here >= end && starts.is_empty()) {
                break;
            }
            let Some(at) = self.next_cell()? else { break };
            let Some(c) = cell(&self.buf[at..at + CELL]) else { continue };
            if c.pid != self.tracks[track].pid {
                continue;
            }
            if !c.start {
                if let Some((_, data, _)) = starts.back_mut() {
                    let data: &mut Vec<u8> = data;
                    // The kind of picture shows at the start.
                    if data.len() < 4096 {
                        data.extend_from_slice(c.payload);
                    }
                }
                continue;
            }
            if let Some((pos, data, entry)) = starts.pop_front()
                && let Some(h) = pes_header(&data)
                && let Some(p) = h.pts
            {
                let t = micros(unwrap(p, self.anywhere()) - self.base);
                let body = data.get(h.data..).unwrap_or(&[]);
                if t <= to && (!video || entry || is_key(body, self.tracks[track].codec)) {
                    best = Some((pos, t));
                }
            }
            if here >= end {
                break;
            }
            starts.push_back((here, c.payload.to_vec(), c.entry));
        }
        Ok(best)
    }
}

fn is_video(c: Codec) -> bool {
    matches!(c, Codec::H264 | Codec::Hevc)
}

/// Reads until `b` is full or the file ends.
fn read_full(f: &mut File, b: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match f.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}

/// Streams of a program: number, kind, codec, language. Codecs this player does not
/// know are listed as such, so that they can be named.
fn streams_of(s: &[u8]) -> Vec<(u16, StreamKind, Codec, Option<String>)> {
    let mut out = Vec::new();
    let word = |at: usize| s.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let Some(info) = word(10) else { return out };
    let mut at = 12 + (info & 0xfff) as usize;
    while let (Some(&kind), Some(pid), Some(n)) = (s.get(at), word(at + 1), word(at + 3)) {
        let n = (n & 0xfff) as usize;
        let about = s.get(at + 5..(at + 5 + n).min(s.len())).unwrap_or(&[]);
        at += 5 + n;
        let (kind, codec) = match kind {
            0x1b => (StreamKind::Video, Codec::H264),
            0x24 => (StreamKind::Video, Codec::Hevc),
            0x0f => (StreamKind::Audio, Codec::Aac),
            0x03 | 0x04 => (StreamKind::Audio, Codec::Mp3),
            0x81 => (StreamKind::Audio, Codec::Ac3),
            0x84 | 0x87 | 0xa1 => (StreamKind::Audio, Codec::Eac3),
            // DTS and the two kinds of DTS-HD.
            0x82 | 0x85 | 0x86 => (StreamKind::Audio, Codec::Dts),
            // MPEG-1, 2 and 4, VC-1; then LATM and TrueHD.
            0x01 | 0x02 | 0x10 | 0xea => (StreamKind::Video, Codec::Unknown),
            0x11 | 0x83 => (StreamKind::Audio, Codec::Unknown),
            // European broadcasts name AC-3, E-AC-3 and DTS in a descriptor.
            0x06 if let Some(codec) = tags(about).find_map(named) => (StreamKind::Audio, codec),
            // Nameless: found out from what is in it, unless it is known to be
            // subtitles or teletext.
            0x06 if !tags(about).any(|(tag, _)| matches!(tag, 0x45 | 0x46 | 0x56 | 0x59)) => (StreamKind::Audio, GUESS),
            _ => continue,
        };
        let language = tags(about)
            .find_map(|(tag, body)| body.get(..3).filter(|l| tag == 0x0a && l.iter().all(u8::is_ascii_alphabetic)))
            .map(|l| String::from_utf8_lossy(l).to_lowercase());
        out.push((pid & 0x1fff, kind, codec, language));
    }
    // Pictures first, as in other containers.
    out.sort_by_key(|s| s.1 != StreamKind::Video);
    out
}

/// The sound a descriptor names.
fn named((tag, body): (u8, &[u8])) -> Option<Codec> {
    match (tag, body.get(..4)) {
        (0x6a, _) | (5, Some(b"AC-3")) => Some(Codec::Ac3),
        (0x7a, _) | (5, Some(b"EAC3")) => Some(Codec::Eac3),
        (0x7b, _) | (5, Some(b"DTS1" | b"DTS2" | b"DTS3")) => Some(Codec::Dts),
        _ => None,
    }
}

/// Descriptors: tag and content.
fn tags(mut d: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&tag, &len) = (d.first()?, d.get(1)?);
        let body = d.get(2..2 + len as usize)?;
        d = &d[2 + len as usize..];
        Some((tag, body))
    })
}

fn is_key(unit: &[u8], codec: Codec) -> bool {
    nal_units(unit).any(|n| match (codec, n.first()) {
        (Codec::H264, Some(h)) => h & 0x1f == 5,
        (Codec::Hevc, Some(h)) => (16..=21).contains(&(h >> 1 & 0x3f)),
        _ => false,
    })
}

fn frame_header(b: &[u8], codec: Codec) -> Option<crate::bits::AudioFrame> {
    match codec {
        Codec::Aac => adts(b),
        Codec::Ac3 | Codec::Eac3 => ac3(b),
        Codec::Dts => dts(b),
        _ => mpeg_audio(b),
    }
}

fn find_frame(b: &[u8], codec: Codec) -> Option<crate::bits::AudioFrame> {
    (0..b.len()).find_map(|at| {
        let h = frame_header(&b[at..], codec)?;
        // Followed by another one, or by the end: not a chance match.
        let next = b.get(at + h.size..)?;
        // What follows a DTS frame may be the rest of DTS-HD; its mark is long
        // enough not to be a chance match either.
        (codec == Codec::Dts || next.len() < 8 || frame_header(next, codec).is_some()).then_some(h)
    })
}

/// Whether `b` is nothing but frames of this codec, and more than one.
fn is_run_of(b: &[u8], codec: Codec) -> bool {
    let mut at = 0;
    let mut n = 0;
    while let Some(h) = b.get(at..).and_then(|b| frame_header(b, codec)) {
        at += h.size;
        n += 1;
    }
    n > 1 && at + 9 > b.len()
}

impl Demuxer for TsDemuxer {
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
            let Some((i, unit, pts, dts, entry)) = self.next_unit()? else { return Ok(None) };
            self.queue(i, unit, pts, dts, entry);
        }
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        let track = self.tracks.iter().position(|t| is_video(t.codec)).unwrap_or(0);
        // Halve the file until the target is known to within a step.
        let (mut low, mut high) = (self.first, self.len);
        while high - low > STEP {
            let mid = low + (high - low) / 2;
            match self.time_after(mid, track)? {
                Some(t) if t <= to => low = mid,
                _ => high = mid,
            }
        }
        // Then look back from there for an entry point.
        let mut end = (high + STEP).min(self.len);
        let mut from = low;
        let found = loop {
            if let Some(k) = self.last_key(from, end, track, to)? {
                break Some(k);
            }
            if from <= self.first {
                break None;
            }
            end = from;
            from = from.saturating_sub(STEP * 2).max(self.first);
        };
        let (pos, t) = match found {
            Some(k) => k,
            None => (self.first, self.time_after(self.first, track)?.unwrap_or(0)),
        };
        self.go(pos)?;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_go_on_when_the_counter_starts_over() {
        assert_eq!(unwrap(5, WRAP - 10), WRAP + 5);
        assert_eq!(unwrap(WRAP - 10, WRAP + 5), WRAP - 10);
        assert_eq!(unwrap(100, 90), 100);
        assert_eq!(micros(90_000), 1_000_000);
    }

    #[test]
    fn cells_are_found_at_every_spacing() {
        for (at, stride) in [(0, 188), (4, 192), (0, 204), (37, 188)] {
            let mut b = vec![0u8; 204 * 9];
            for i in (at..b.len()).step_by(stride) {
                b[i] = SYNC;
            }
            assert_eq!(layout(&b), Some((at, stride)));
        }
        assert_eq!(layout(&[0; 1836]), None);
        assert_eq!(layout(&[SYNC]), None);
        assert_eq!(layout(&[]), None);
    }

    #[test]
    fn stamps() {
        // PTS 1:00:00 = 324_000_000 ticks, DTS one frame earlier.
        let put = |tag: u8, t: i64| {
            [tag << 4 | ((t >> 30 & 7) as u8) << 1 | 1, (t >> 22) as u8, ((t >> 15 & 0x7f) as u8) << 1 | 1, (t >> 7) as u8, ((t & 0x7f) as u8) << 1 | 1]
        };
        let mut b = vec![0, 0, 1, 0xe0, 0, 0, 0x80, 0xc0, 10];
        b.extend(put(3, 324_000_000));
        b.extend(put(1, 323_997_000));
        let h = pes_header(&b).unwrap();
        assert_eq!((h.pts, h.dts, h.data), (Some(324_000_000), Some(323_997_000), 19));
        assert!(pes_header(&b[..5]).is_none());
        assert!(pes_header(&b[..12]).unwrap().pts.is_none());
    }
}
