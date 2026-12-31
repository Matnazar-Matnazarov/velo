//! Sound without a container, as some broadcasts send it next to the pictures:
//! frames one after the other, and in front of each piece a tag that says when
//! it is to be heard.

use std::collections::VecDeque;

use velo_core::{Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};

use crate::Source;
use crate::mpeg::{Frames, find_frame, micros};

const CODECS: [Codec; 4] = [Codec::Aac, Codec::Ac3, Codec::Eac3, Codec::Mp3];
const CHUNK: usize = 16 << 10;

pub struct PackedDemuxer {
    file: Source,
    /// Place in the file of the end of `buf`.
    at: u64,
    buf: Vec<u8>,
    ended: bool,
    stream: [StreamInfo; 1],
    /// The time of the first frame, as its tag has it.
    pub first: Micros,
    next: Micros,
    frames: Frames,
    ready: VecDeque<Packet>,
}

/// Length of the tag at the start of `b`, and the time in it in ticks of 90 kHz.
fn tag(b: &[u8]) -> Option<(usize, Option<i64>)> {
    if b.len() < 10 || !b.starts_with(b"ID3") {
        return None;
    }
    let size = b[6..10].iter().fold(0, |n, b| n << 7 | (b & 0x7f) as usize);
    const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
    let body = &b[10..b.len().min(10 + size)];
    let at = body.windows(OWNER.len()).position(|w| w == OWNER).map(|i| i + OWNER.len());
    let time = at.and_then(|i| body.get(i..i + 8)).and_then(|t| t.try_into().ok()).map(i64::from_be_bytes);
    Some((10 + size, time))
}

/// The kind of sound that begins there, maybe after a tag.
fn codec_of(head: &[u8]) -> Option<Codec> {
    let from = tag(head).map_or(0, |t| t.0);
    let b = head.get(from..)?;
    CODECS.into_iter().find(|&c| crate::mpeg::frame_header(b, c).is_some() && find_frame(b, c).is_some())
}

pub fn is_packed(head: &[u8]) -> bool {
    head.starts_with(b"ID3") || codec_of(head).is_some()
}

impl PackedDemuxer {
    pub fn open(file: Source) -> Result<Self> {
        let mut head = vec![0; 64 << 10];
        let n = file.read_at(&mut head, 0)?;
        head.truncate(n);
        let codec = codec_of(&head).ok_or_else(|| Error::Unsupported("sound of an unknown kind".into()))?;
        let (from, time) = tag(&head).unwrap_or((0, None));
        let h = find_frame(&head[from..], codec).ok_or_else(|| Error::Malformed("no sound".into()))?;
        let codec = match codec {
            Codec::Mp3 if h.layer == 2 => Codec::Mp2,
            Codec::Ac3 if h.layer > 10 => Codec::Eac3,
            c => c,
        };
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec,
            extradata: if codec == Codec::Aac {
                Extradata::AudioSpecificConfig(h.config.to_vec())
            } else {
                Extradata::None
            },
            width: 0,
            height: 0,
            sample_rate: h.rate,
            channels: h.channels,
            language: None,
            title: None,
            default: true,
            rotation: 0,
            pixel_aspect: 1.0,
            codes: Codes::default(),
            interlacing: None,
        };
        let first = micros(time.unwrap_or(0));
        Ok(Self {
            file,
            at: 0,
            buf: Vec::new(),
            ended: false,
            stream: [stream],
            first,
            next: first,
            frames: Frames::default(),
            ready: VecDeque::new(),
        })
    }

    /// Reads on until some frames are whole.
    fn fill(&mut self) -> Result<()> {
        while self.ready.is_empty() && !(self.ended && self.buf.is_empty()) {
            if !self.ended {
                let old = self.buf.len();
                self.buf.resize(old + CHUNK, 0);
                let n = self.file.read_at(&mut self.buf[old..], self.at)?;
                self.buf.truncate(old + n);
                self.at += n as u64;
                self.ended = n < CHUNK;
            }
            // Up to the next tag, of which all has to be there.
            let next = self.buf.windows(3).position(|w| w == b"ID3");
            if next == Some(0) {
                let (len, time) = tag(&self.buf).unwrap_or((3, None));
                if self.buf.len() < len.max(10) && !self.ended {
                    continue;
                }
                self.buf.drain(..len.min(self.buf.len()));
                if let Some(t) = time {
                    self.next = micros(t);
                }
                continue;
            }
            // The first letters of a tag may be the last bytes.
            let end = next.unwrap_or(if self.ended { self.buf.len() } else { self.buf.len().saturating_sub(10) });
            let piece: Vec<u8> = self.buf.drain(..end).collect();
            self.frames.push(&piece, self.stream[0].codec, 0, self.next, &mut self.ready);
            if let Some(p) = self.ready.back() {
                self.next = p.pts + p.duration;
            }
        }
        Ok(())
    }
}

impl Demuxer for PackedDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.stream
    }

    fn duration(&self) -> Option<Micros> {
        None
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        self.fill()?;
        Ok(self.ready.pop_front())
    }

    fn seek(&mut self, _to: Micros) -> Result<Micros> {
        Err(Error::Unsupported("seeking in sound without a container".into()))
    }
}
