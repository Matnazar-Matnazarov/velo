//! MPEG-2 video (and MPEG-1, which it grew out of) on the CPU: DVDs, older
//! broadcasts and camcorders.

mod bits;
mod idct;
mod motion;
mod picture;
mod slice;
mod tables;

use std::collections::VecDeque;

use velo_core::{Codes, Error, Extradata, Micros, Packet, PixelFormat, Result, StreamInfo, VideoDecoder, VideoFrame};

use bits::parts;
use motion::{Frame, Lines};
use picture::{Kind, Picture, Sequence};
use slice::Canvas;

/// What the parts of a stream begin with.
const PICTURE: u8 = 0;
const SLICES: std::ops::RangeInclusive<u8> = 1..=0xaf;
const SEQUENCE: u8 = 0xb3;
const EXTENSION: u8 = 0xb5;
const GROUP: u8 = 0xb8;

/// A picture that others refer to, and what is needed to show it.
#[derive(Clone, Copy)]
struct Shown {
    pts: Micros,
    interlaced: bool,
}

/// The frame being drawn.
struct Drawing {
    kind: Kind,
    about: Shown,
    /// The field that is there, while the other one is still to come.
    half: Option<bool>,
}

#[derive(Default)]
pub struct Mpeg2Cpu {
    sequence: Option<Sequence>,
    /// The picture its slices are read for.
    picture: Option<Picture>,
    /// One is drawn, the others are the last two that others refer to.
    frames: [Frame; 3],
    drawing: Option<Drawing>,
    current: usize,
    /// The last two references, the newer second.
    around: [Option<usize>; 2],
    /// The newer one when it has not been shown yet.
    waiting: Option<Shown>,
    /// Pictures shown before the first of a group need none from before it.
    closed: bool,
    /// The macroblocks of the picture that are drawn.
    done: Vec<bool>,
    out: VecDeque<VideoFrame>,
    /// Buffers of pictures that have been shown.
    spare: Vec<[Vec<u8>; 3]>,
    codes: Codes,
}

impl Mpeg2Cpu {
    pub fn new(stream: &StreamInfo) -> Result<Self> {
        let mut d = Self { codes: stream.codes, ..Self::default() };
        if let Extradata::Raw(headers) = &stream.extradata {
            d.read(headers, 0)?;
        }
        Ok(d)
    }

    fn read(&mut self, data: &[u8], pts: Micros) -> Result<()> {
        let (mut drawn, mut lost) = (0, 0);
        // Extensions belong to what came before them.
        let mut last = SEQUENCE;
        for (what, part) in parts(data) {
            match what {
                SEQUENCE => {
                    self.end();
                    self.sequence = Sequence::read(part).or(self.sequence.take());
                }
                EXTENSION => {
                    if let Some(s) = &mut self.sequence {
                        s.extend(part);
                        if let Some(p) = &mut self.picture {
                            p.extend(part, s);
                        }
                    }
                    continue;
                }
                GROUP => {
                    let bit = |b: u8| part.get(3).is_some_and(|v| v & b != 0);
                    // The second says that what was before it has been cut off.
                    self.closed = bit(0x40) && !bit(0x20);
                }
                PICTURE => {
                    self.end();
                    self.picture = self.sequence.as_ref().and_then(|s| Picture::read(part, s));
                }
                _ if SLICES.contains(&what) => {
                    if !SLICES.contains(&last) && !self.begin(pts)? {
                        self.picture = None;
                    }
                    match self.slice(what as usize - 1, part) {
                        None => {}
                        Some(Ok(())) => drawn += 1,
                        Some(Err(slice::Damaged)) => lost += 1,
                    }
                }
                _ => {}
            }
            last = what;
        }
        self.end();
        match (drawn, lost) {
            (_, 0) => Ok(()),
            (0, _) => Err(Error::Decode("mpeg2: damaged picture".into())),
            _ => {
                log::debug!("mpeg2: {lost} of {} slices are damaged", drawn + lost);
                Ok(())
            }
        }
    }

    /// Gets ready to draw `picture`; `false` if that cannot be done.
    fn begin(&mut self, pts: Micros) -> Result<bool> {
        let (Some(s), Some(p)) = (&self.sequence, &self.picture) else { return Ok(false) };
        if s.chroma != 1 {
            return Err(Error::Unsupported("MPEG-2 video for studios (4:2:2)".into()));
        }
        let (width, height) = (s.width, s.height);
        let blocks = width.div_ceil(16) * height.div_ceil(32) * 2;
        self.done.clear();
        self.done.resize(if p.field.is_some() { blocks / 2 } else { blocks }, false);
        let (kind, field) = (p.kind, p.field);
        let about = Shown { pts, interlaced: !p.progressive && !s.progressive };

        if let (Some(d), Some(f)) = (&mut self.drawing, field)
            && d.half == Some(!f)
            && d.kind.is_reference() == kind.is_reference()
        {
            d.half = None;
            return Ok(true);
        }
        // The other field never came.
        self.complete();
        if !self.frames[0].fits(width, height) {
            self.waiting = None;
            self.around = [None; 2];
            self.spare.clear();
            self.frames = std::array::from_fn(|_| Frame::new(width, height));
        }
        let there = match kind {
            Kind::I => true,
            Kind::P => self.around[1].is_some(),
            Kind::B => self.around[1].is_some() && (self.around[0].is_some() || self.closed),
        };
        if !there {
            return Ok(false);
        }
        let kept = if kind.is_reference() {
            self.show_waiting();
            [None, self.around[1]]
        } else {
            self.around
        };
        self.current = (0..3).find(|i| !kept.contains(&Some(*i))).expect("three frames, two of them kept");
        self.drawing = Some(Drawing { kind, about, half: field });
        Ok(true)
    }

    fn slice(&mut self, row: usize, data: &[u8]) -> Option<Result<(), slice::Damaged>> {
        let (Some(s), Some(p), Some(d)) = (&self.sequence, &self.picture, &self.drawing) else { return None };
        let [older, newer] = self.around;
        // Without one of them there is at least the other.
        let around = if p.kind == Kind::B { [older.or(newer), newer] } else { [newer; 2] };
        let width = s.width.div_ceil(16);
        let mut canvas = Canvas {
            picture: p,
            size: (width, self.done.len() / width),
            tall: s.height > 2800,
            frames: &mut self.frames,
            current: self.current,
            around: around.map(|i| i.unwrap_or(self.current)),
            second: p.field.is_some() && d.half.is_none(),
            done: &mut self.done,
        };
        Some(slice::decode(&mut canvas, row, data))
    }

    /// The slices of a picture are over.
    fn end(&mut self) {
        let Some(p) = self.picture.take() else { return };
        if self.drawing.is_none() {
            return;
        }
        if let (Some(from), Some(s)) = (self.around[1], &self.sequence) {
            // What was lost stays as it is in the picture before.
            let (first, every) = p.field.map_or(Lines::All, Lines::field).walk();
            let width = s.width.div_ceil(16);
            for at in (0..self.done.len()).filter(|i| !self.done[*i]) {
                copy_macroblock(&mut self.frames, from, self.current, (at % width, at / width), (first, every));
            }
        }
        if self.drawing.as_ref().is_some_and(|d| d.half.is_none()) {
            self.complete();
        }
    }

    /// The frame that is being drawn is whole.
    fn complete(&mut self) {
        let Some(d) = self.drawing.take() else { return };
        if !d.kind.is_reference() {
            let planes = std::mem::take(&mut self.frames[self.current].planes);
            let new = || planes.each_ref().map(|p| vec![0; p.len()]);
            self.frames[self.current].planes = self.spare.pop().unwrap_or_else(new);
            self.show(planes, d.about);
            return;
        }
        self.around = [self.around[1], Some(self.current)];
        self.waiting = Some(d.about);
        if self.sequence.as_ref().is_some_and(|s| s.low_delay) {
            self.show_waiting();
        }
    }

    /// Shows the newer reference: nothing comes before it any more.
    fn show_waiting(&mut self) {
        let (Some(about), Some(i)) = (self.waiting.take(), self.around[1]) else { return };
        let mut planes = self.spare.pop().unwrap_or_default();
        for (to, from) in planes.iter_mut().zip(&self.frames[i].planes) {
            to.clear();
            to.extend_from_slice(from);
        }
        self.show(planes, about);
    }

    fn show(&mut self, planes: [Vec<u8>; 3], about: Shown) {
        let Some(s) = &self.sequence else { return };
        self.out.push_back(VideoFrame {
            pts: about.pts,
            width: s.width as u32,
            height: s.height as u32,
            format: PixelFormat::I420,
            color: s.codes.or(self.codes).resolve(s.height as u32),
            planes,
            strides: self.frames[0].strides,
            interlaced: about.interlaced,
            gpu: None,
        });
    }
}

fn copy_macroblock(
    frames: &mut [Frame; 3],
    from: usize,
    to: usize,
    (x, y): (usize, usize),
    (first, every): (usize, usize),
) {
    let Ok([from, to]) = frames.get_disjoint_mut([from, to]) else { return };
    for (i, size) in [16, 8, 8].into_iter().enumerate() {
        let stride = to.strides[i];
        for line in 0..size {
            let at = ((y * size + line) * every + first) * stride + x * size;
            to.planes[i][at..at + size].copy_from_slice(&from.planes[i][at..at + size]);
        }
    }
}

impl VideoDecoder for Mpeg2Cpu {
    fn name(&self) -> &'static str {
        "mpeg2/cpu"
    }

    fn send(&mut self, p: &Packet) -> Result<()> {
        self.read(&p.data, p.pts)
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn drain(&mut self) {
        self.complete();
        self.show_waiting();
    }

    fn reset(&mut self) {
        self.picture = None;
        self.drawing = None;
        self.around = [None; 2];
        self.waiting = None;
        self.closed = false;
        self.out.clear();
    }

    fn recycle(&mut self, f: VideoFrame) {
        let fits = f.planes.iter().zip(&self.frames[0].planes).all(|(a, b)| a.len() == b.len());
        if fits && self.spare.len() < 4 {
            self.spare.push(f.planes);
        }
    }

    fn disposable(&self, p: &Packet) -> bool {
        let first = parts(&p.data).find(|p| p.0 == PICTURE);
        first.and_then(|(_, header)| picture::kind(header)) == Some(Kind::B)
    }
}
