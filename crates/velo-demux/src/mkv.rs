//! Matroska / WebM.

use std::fs::File;
use std::io::BufReader;

use velo_core::{Chapter, Codec, Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};
use matroska_demuxer::{Frame, MatroskaFile, TrackType};

pub struct MkvDemuxer {
    file: MatroskaFile<BufReader<File>>,
    streams: Vec<StreamInfo>,
    /// Matroska track number -> index in `streams`.
    track_map: Vec<(u64, usize)>,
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
        id if id.starts_with("A_AAC") => Codec::Aac,
        id if id.starts_with("A_PCM") => Codec::Pcm,
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => Codec::SubRip,
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Codec::Ass,
        "S_TEXT/WEBVTT" => Codec::WebVtt,
        _ => Codec::Unknown,
    }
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
                (_, None) => Extradata::None,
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
            });
            track_map.push((t.track_number().get(), index));
        }

        Ok(Self {
            file,
            streams,
            track_map,
            tick_ns,
            duration,
            video_track,
            frame: Frame::default(),
            pending: Default::default(),
        })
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
            return Ok(Some(Packet {
                stream,
                pts,
                dts: pts,
                duration: self.frame.duration.map(|d| self.to_us(d)).unwrap_or(0),
                // Audio frames are all independently decodable.
                keyframe: !is_video || self.frame.is_keyframe.unwrap_or(false),
                data: std::mem::take(&mut self.frame.data),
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
