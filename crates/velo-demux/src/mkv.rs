//! Matroska / WebM.

use std::fs::File;
use std::io::BufReader;

use matroska_demuxer::{
    Colour, ContentCompAlgo, ContentEncodingValue, Frame, MatrixCoefficients, MatroskaFile, Primaries, Range, TrackEntry,
    TrackType, TransferCharacteristics,
};
use velo_core::{Chapter, Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, PcmFormat, Result, StreamInfo, StreamKind};

use crate::mend;

pub struct MkvDemuxer {
    file: MatroskaFile<BufReader<File>>,
    streams: Vec<StreamInfo>,
    /// Matroska track number -> index in `streams`.
    track_map: Vec<(u64, usize)>,
    /// Bytes every packet of a stream starts with, which the file leaves out.
    stripped: Vec<Vec<u8>>,
    /// Nanoseconds per Matroska tick.
    tick_ns: u64,
    duration: Option<Micros>,
    video_track: Option<u64>,
    frame: Frame,
    /// Packets read ahead while aligning a seek to a keyframe.
    pending: std::collections::VecDeque<Packet>,
}

fn codec_of(id: &str) -> Codec {
    match id {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_VP8" => Codec::Vp8,
        "V_VP9" => Codec::Vp9,
        "V_AV1" => Codec::Av1,
        "A_OPUS" => Codec::Opus,
        "A_VORBIS" => Codec::Vorbis,
        "A_FLAC" => Codec::Flac,
        "A_MPEG/L3" => Codec::Mp3,
        "A_MPEG/L2" => Codec::Mp2,
        // Also with a kind behind it, as in "A_AC3/BSID9".
        id if id.starts_with("A_AC3") => Codec::Ac3,
        id if id.starts_with("A_EAC3") => Codec::Eac3,
        // DTS Express has no core to decode.
        "A_DTS/EXPRESS" => Codec::Unknown,
        id if id.starts_with("A_DTS") => Codec::Dts,
        id if id.starts_with("A_AAC") => Codec::Aac,
        id if id.starts_with("A_PCM") => Codec::Pcm,
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => Codec::SubRip,
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Codec::Ass,
        "S_TEXT/WEBVTT" => Codec::WebVtt,
        _ => Codec::Unknown,
    }
}

/// The start of every packet that was cut off to save space; older versions of
/// mkvmerge did so with AC-3 and DTS.
fn stripped(t: &TrackEntry) -> Vec<u8> {
    let encodings = t.content_encodings().unwrap_or_default();
    let found = encodings.iter().filter(|e| e.scope() & 1 != 0).find_map(|e| match e.encoding() {
        ContentEncodingValue::Compression(c) if c.algo() == ContentCompAlgo::Stripping => c.settings(),
        _ => None,
    });
    found.map(<[u8]>::to_vec).unwrap_or_default()
}

/// How the samples of a PCM track are written.
fn pcm_format(id: &str, bits: u16) -> PcmFormat {
    PcmFormat { bits, big_endian: id == "A_PCM/INT/BIG", float: id == "A_PCM/FLOAT/IEEE", signed: bits > 8 }
}

/// FLAC decoders want the stream information alone, without the mark of a
/// file and the header before it.
pub(crate) fn flac_info(p: &[u8]) -> Vec<u8> {
    let info = p.strip_prefix(b"fLaC").and_then(|p| p.get(4..38));
    info.unwrap_or(p).to_vec()
}

/// Only the kinds that make a difference on the screen.
fn codes(c: &Colour) -> Codes {
    let mut codes = Codes::default();
    if let Some(p) = c.primaries() {
        codes.primaries = match p {
            Primaries::Bt709 => 1,
            Primaries::Bt601 | Primaries::Smpte170 => 6,
            Primaries::Bt2020 => 9,
            _ => codes.primaries,
        };
    }
    if let Some(t) = c.transfer_characteristics() {
        codes.transfer = match t {
            TransferCharacteristics::Bt2100 => 16,
            TransferCharacteristics::Hlg => 18,
            TransferCharacteristics::Unknown => codes.transfer,
            _ => 1,
        };
    }
    if let Some(m) = c.matrix_coefficients() {
        codes.matrix = match m {
            MatrixCoefficients::Bt709 => 1,
            MatrixCoefficients::Fcc73682 | MatrixCoefficients::Bt470bg | MatrixCoefficients::Smpte170 => 6,
            MatrixCoefficients::Bt2020Ncl | MatrixCoefficients::Bt2020Cl => 9,
            _ => codes.matrix,
        };
    }
    codes.full_range = match c.range() {
        Some(Range::Broadcast) => Some(false),
        Some(Range::Full) => Some(true),
        _ => None,
    };
    codes
}

impl MkvDemuxer {
    pub fn open(file: File) -> Result<Self> {
        let file = MatroskaFile::open(BufReader::with_capacity(1 << 16, file))
            .map_err(|e| Error::Malformed(format!("matroska: {e}")))?;
        let tick_ns = file.info().timestamp_scale().get();
        let duration = file
            .info()
            .duration()
            .map(|ticks| (ticks * tick_ns as f64 / 1000.0) as Micros);

        let mut streams = Vec::new();
        let mut track_map = Vec::new();
        let mut start_bytes = Vec::new();
        let mut video_track = None;
        for t in file.tracks() {
            let kind = match t.track_type() {
                TrackType::Video => StreamKind::Video,
                TrackType::Audio => StreamKind::Audio,
                TrackType::Subtitle => StreamKind::Subtitle,
                _ => continue,
            };
            let codec = codec_of(t.codec_id());
            let private = t.codec_private().map(<[u8]>::to_vec);
            let extradata = match (codec, private) {
                (Codec::Pcm, _) => {
                    let bits = t.audio().and_then(|a| a.bit_depth()).map_or(16, |b| b.get() as u16);
                    Extradata::Pcm(pcm_format(t.codec_id(), bits))
                }
                (_, None) => Extradata::None,
                (Codec::Flac, Some(p)) => Extradata::Raw(flac_info(&p)),
                (Codec::H264, Some(p)) => Extradata::Avcc(p),
                (Codec::Hevc, Some(p)) => Extradata::Hvcc(p),
                (Codec::Av1, Some(p)) => Extradata::Av1c(p),
                (Codec::Aac, Some(p)) => Extradata::AudioSpecificConfig(p),
                (_, Some(p)) => Extradata::Raw(p),
            };
            let index = streams.len();
            let (width, height) = t
                .video()
                .map(|v| (v.pixel_width().get() as u32, v.pixel_height().get() as u32))
                .unwrap_or_default();
            let pixel_aspect = t
                .video()
                .and_then(|v| Some((v.display_width()?.get() as f64, v.display_height()?.get() as f64)))
                .map_or(1.0, |d| velo_core::pixel_aspect((width, height), d));
            let (sample_rate, channels) = t
                .audio()
                .map(|a| (a.sampling_frequency() as u32, a.channels().get() as u16))
                .unwrap_or_default();
            if kind == StreamKind::Video && video_track.is_none() && codec != Codec::Unknown {
                video_track = Some(t.track_number().get());
            }
            streams.push(StreamInfo {
                index,
                kind,
                codec,
                extradata,
                width,
                height,
                sample_rate,
                channels,
                language: t.language().map(str::to_owned),
                title: t.name().map(str::to_owned),
                default: t.flag_default(),
                rotation: 0,
                pixel_aspect,
                codes: t.video().and_then(|v| v.colour()).map(codes).unwrap_or_default(),
            });
            mend::colours(streams.last_mut().expect("just added"));
            track_map.push((t.track_number().get(), index));
            start_bytes.push(stripped(t));
        }

        let mut demuxer = Self {
            file,
            streams,
            track_map,
            stripped: start_bytes,
            tick_ns,
            duration,
            video_track,
            frame: Frame::default(),
            pending: Default::default(),
        };
        demuxer.find_sets();
        Ok(demuxer)
    }

    /// Looks for the parameter sets in the first pictures if the header has
    /// none. What is read for that is given out again.
    fn find_sets(&mut self) {
        let Some(video) = self.track_map.iter().find(|(n, _)| Some(*n) == self.video_track).map(|m| m.1) else { return };
        if !mend::lacks_sets(&self.streams[video]) {
            return;
        }
        for _ in 0..256 {
            let Ok(Some(p)) = self.read_raw() else { break };
            let found = p.stream == video && mend::from_keyframe(&mut self.streams[video], &p.data);
            self.pending.push_back(p);
            if found {
                break;
            }
        }
    }

    fn to_us(&self, ticks: u64) -> Micros {
        (ticks as u128 * self.tick_ns as u128 / 1000) as Micros
    }

    fn to_ticks(&self, us: Micros) -> u64 {
        (us.max(0) as u128 * 1000 / self.tick_ns as u128) as u64
    }

    fn read_raw(&mut self) -> Result<Option<Packet>> {
        loop {
            let more = self
                .file
                .next_frame(&mut self.frame)
                .map_err(|e| Error::Malformed(format!("matroska: {e}")))?;
            if !more {
                return Ok(None);
            }
            let Some(&(_, stream)) = self.track_map.iter().find(|(n, _)| *n == self.frame.track) else {
                continue;
            };
            let pts = self.to_us(self.frame.timestamp);
            let is_video = Some(self.frame.track) == self.video_track;
            let mut data = std::mem::take(&mut self.frame.data);
            if !self.stripped[stream].is_empty() {
                data.splice(..0, self.stripped[stream].iter().copied());
            }
            return Ok(Some(Packet {
                stream,
                pts,
                dts: pts,
                duration: self.frame.duration.map(|d| self.to_us(d)).unwrap_or(0),
                // Audio frames are all independently decodable.
                keyframe: !is_video || self.frame.is_keyframe.unwrap_or(false),
                data,
            }));
        }
    }
}

impl Demuxer for MkvDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn duration(&self) -> Option<Micros> {
        self.duration
    }

    fn chapters(&self) -> Vec<Chapter> {
        // Editions are alternative chapter lists; the first is the main one.
        let atoms = self.file.chapters().and_then(|e| e.first()).map_or(&[][..], |e| e.chapter_atoms());
        let mut v: Vec<Chapter> = atoms
            .iter()
            .map(|a| Chapter {
                // Chapter times are nanoseconds whatever the timestamp scale.
                start: (a.time_start() / 1000) as Micros,
                title: a.displays().first().map(|d| d.string().trim().to_owned()).unwrap_or_default(),
            })
            .collect();
        v.sort_by_key(|c| c.start);
        v.dedup_by_key(|c| c.start);
        v
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(p) = self.pending.pop_front() {
            return Ok(Some(p));
        }
        self.read_raw()
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        self.pending.clear();
        let Some(video) = self.video_track else {
            self.file
                .seek(self.to_ticks(to))
                .map_err(|e| Error::Malformed(format!("matroska seek: {e}")))?;
            return Ok(to);
        };
        let video_index = self.track_map.iter().find(|(n, _)| *n == video).map(|m| m.1);
        // Matroska seeks land on the first block after the target, which is
        // rarely a keyframe. Step back until the first video keyframe found is
        // at or before the target, then replay from there.
        let mut back: Micros = 0;
        for _ in 0..8 {
            let start = (to - back).max(0);
            self.file
                .seek(self.to_ticks(start))
                .map_err(|e| Error::Malformed(format!("matroska seek: {e}")))?;
            let mut buffered = Vec::new();
            let key = loop {
                match self.read_raw()? {
                    None => break None,
                    Some(p) => {
                        let hit = Some(p.stream) == video_index && p.keyframe;
                        let pts = p.pts;
                        buffered.push(p);
                        if hit {
                            break Some(pts);
                        }
                        if buffered.len() > 4096 {
                            break None;
                        }
                    }
                }
            };
            match key {
                Some(k) if k <= to || start == 0 => {
                    // Drop anything before the keyframe: it cannot be shown cleanly.
                    let first = buffered.iter().position(|p| Some(p.stream) == video_index && p.keyframe);
                    let first = first.unwrap_or(0);
                    self.pending.extend(buffered.into_iter().skip(first).filter(|p| p.pts >= k - 50_000));
                    return Ok(k);
                }
                None if start == 0 => return Ok(0),
                _ => back = if back == 0 { 2_000_000 } else { back * 2 },
            }
        }
        Ok(to)
    }
}
