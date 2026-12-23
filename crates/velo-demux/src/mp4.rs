//! MP4 / MOV (ISO base media). Only the index (`moov`) is parsed up front;
//! sample data is read on demand with positioned reads.

use std::fs::File;
use std::os::unix::fs::FileExt;

use velo_core::{Codec, Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};
use re_mp4::{Mp4, StsdBoxContent, TrackKind};

/// What is kept per sample. A film several hours long has millions of them, so
/// this holds only what playback needs (re_mp4's own record is twice as big).
#[derive(Clone, Copy)]
struct Sample {
    offset: u64,
    /// Decode time in track ticks.
    dts: i64,
    size: u32,
    /// Composition time minus decode time.
    cts_offset: i32,
    duration: u32,
    sync: bool,
}

impl Sample {
    fn pts(&self) -> i64 {
        self.dts + self.cts_offset as i64
    }
}

impl From<&re_mp4::Sample> for Sample {
    fn from(s: &re_mp4::Sample) -> Self {
        Self {
            offset: s.offset,
            dts: s.decode_timestamp,
            size: s.size.try_into().unwrap_or(u32::MAX),
            cts_offset: (s.composition_timestamp - s.decode_timestamp).try_into().unwrap_or(0),
            duration: s.duration.try_into().unwrap_or(0),
            sync: s.is_sync,
        }
    }
}

struct TrackState {
    samples: Vec<Sample>,
    timescale: u64,
    cursor: usize,
}

pub struct Mp4Demuxer {
    file: File,
    size: u64,
    streams: Vec<StreamInfo>,
    tracks: Vec<TrackState>,
    duration: Option<Micros>,
    video: Option<usize>,
}

fn us(t: i64, timescale: u64) -> Micros {
    (t as i128 * 1_000_000 / timescale.max(1) as i128) as Micros
}

/// Clockwise turn asked for by a track matrix (`a`, `b` are its first row).
/// Phones record sideways and rely on this. Only right angles are used.
fn rotation(a: i32, b: i32) -> u16 {
    if a.unsigned_abs() >= b.unsigned_abs() {
        if a < 0 { 180 } else { 0 }
    } else if b > 0 {
        90
    } else {
        270
    }
}

/// AudioSpecificConfig for AAC from the fields re_mp4 exposes.
fn aac_config(profile: u8, freq_index: u8, chan_conf: u8) -> Vec<u8> {
    // HE-AAC (SBR, 5) and HE-AACv2 (PS, 29) carry an AAC-LC core; the
    // first frequency index is the core rate. The decoder plays the core.
    let object_type = if matches!(profile, 5 | 29) { 2 } else { profile.max(1) };
    vec![
        (object_type << 3) | (freq_index >> 1),
        ((freq_index & 1) << 7) | (chan_conf << 3),
    ]
}

/// Finds the Opus sample entry's `dOps` box in `moov` and rebuilds the
/// `OpusHead` header decoders expect (as Ogg and Matroska carry it).
/// Returns (OpusHead, channels, input sample rate).
fn opus_head(file: &File, size: u64) -> Option<(Vec<u8>, u16, u32)> {
    // Walk the top-level boxes to moov; it is small enough to read whole.
    let mut at = 0u64;
    let moov = loop {
        if at + 8 > size {
            return None;
        }
        let mut h = [0u8; 16];
        file.read_exact_at(&mut h[..8], at).ok()?;
        let mut len = u32::from_be_bytes(h[..4].try_into().ok()?) as u64;
        let mut header = 8;
        if len == 1 {
            file.read_exact_at(&mut h[8..16], at + 8).ok()?;
            len = u64::from_be_bytes(h[8..16].try_into().ok()?);
            header = 16;
        } else if len == 0 {
            len = size - at;
        }
        if len < header {
            return None;
        }
        if &h[4..8] == b"moov" {
            if len > 256 << 20 {
                return None;
            }
            let mut buf = vec![0u8; (len - header) as usize];
            file.read_exact_at(&mut buf, at + header).ok()?;
            break buf;
        }
        at += len;
    };
    let i = moov.windows(4).position(|w| w == b"dOps")?;
    let d = moov.get(i + 4..)?;
    // dOps: version, channels, pre-skip (BE), rate (BE), gain (BE), family, [table].
    let channels = *d.get(1)?;
    let pre_skip = u16::from_be_bytes(d.get(2..4)?.try_into().ok()?);
    let rate = u32::from_be_bytes(d.get(4..8)?.try_into().ok()?);
    let gain = i16::from_be_bytes(d.get(8..10)?.try_into().ok()?);
    let family = *d.get(10)?;
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, channels]);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&gain.to_le_bytes());
    head.push(family);
    if family != 0 {
        head.extend_from_slice(d.get(11..13 + channels as usize)?);
    }
    Some((head, channels as u16, if rate == 0 { 48_000 } else { rate }))
}

impl Mp4Demuxer {
    pub fn open(file: File) -> Result<Self> {
        let size = file.metadata()?.len();
        let mp4 = Mp4::read(std::io::BufReader::with_capacity(1 << 16, &file), size)
            .map_err(|e| Error::Malformed(format!("mp4: {e}")))?;

        let mut streams = Vec::new();
        let mut tracks = Vec::new();
        let mut video = None;
        let mut duration: Option<Micros> = None;

        for track in mp4.tracks().values() {
            let trak = track.trak(&mp4);
            let content = &trak.mdia.minf.stbl.stsd.contents;
            let (kind, codec) = match (track.kind, content) {
                (Some(TrackKind::Video), StsdBoxContent::Avc1(_)) => (StreamKind::Video, Codec::H264),
                (Some(TrackKind::Video), StsdBoxContent::Hev1(_) | StsdBoxContent::Hvc1(_)) => {
                    (StreamKind::Video, Codec::Hevc)
                }
                (Some(TrackKind::Video), StsdBoxContent::Vp08(_)) => (StreamKind::Video, Codec::Vp8),
                (Some(TrackKind::Video), StsdBoxContent::Vp09(_)) => (StreamKind::Video, Codec::Vp9),
                (Some(TrackKind::Video), StsdBoxContent::Av01(_)) => (StreamKind::Video, Codec::Av1),
                (Some(TrackKind::Audio), StsdBoxContent::Mp4a(_)) => (StreamKind::Audio, Codec::Aac),
                // re_mp4 does not know Opus and leaves such tracks without a kind.
                (_, StsdBoxContent::Unknown(f)) if f.value == *b"Opus" => {
                    (StreamKind::Audio, Codec::Opus)
                }
                (_, StsdBoxContent::Tx3g(_)) => (StreamKind::Subtitle, Codec::MovText),
                (Some(TrackKind::Video), _) => (StreamKind::Video, Codec::Unknown),
                (Some(TrackKind::Audio), _) => (StreamKind::Audio, Codec::Unknown),
                _ => continue,
            };

            let raw = track.raw_codec_config(&mp4);
            let (extradata, sample_rate, channels) = match content {
                StsdBoxContent::Mp4a(a) => {
                    let asc = a.esds.as_ref().map(|e| {
                        let d = &e.es_desc.dec_config.dec_specific;
                        aac_config(d.profile, d.freq_index, d.chan_conf)
                    });
                    (
                        asc.map_or(Extradata::None, Extradata::AudioSpecificConfig),
                        a.samplerate.value() as u32,
                        a.channelcount,
                    )
                }
                _ if codec == Codec::Opus => match opus_head(&file, size) {
                    Some((head, channels, rate)) => (Extradata::Raw(head), rate, channels),
                    None => (Extradata::None, 48_000, 2),
                },
                _ => (
                    match (codec, raw) {
                        (_, None) => Extradata::None,
                        (Codec::H264, Some(r)) => Extradata::Avcc(r),
                        (Codec::Hevc, Some(r)) => Extradata::Hvcc(r),
                        (Codec::Av1, Some(r)) => Extradata::Av1c(r),
                        (_, Some(r)) => Extradata::Raw(r),
                    },
                    0,
                    0,
                ),
            };

            let index = streams.len();
            if kind == StreamKind::Video && video.is_none() && codec != Codec::Unknown {
                video = Some(index);
            }
            let d = us(track.duration as i64, track.timescale);
            duration = Some(duration.map_or(d, |x| x.max(d)));
            // The sample entry has the picture size; the track header only says
            // how large to show it.
            let coded = match content {
                StsdBoxContent::Avc1(c) => (c.width, c.height),
                StsdBoxContent::Hev1(c) | StsdBoxContent::Hvc1(c) => (c.width, c.height),
                StsdBoxContent::Vp08(c) => (c.width, c.height),
                StsdBoxContent::Vp09(c) => (c.width, c.height),
                StsdBoxContent::Av01(c) => (c.width, c.height),
                _ => (0, 0),
            };
            let coded = if coded.0 == 0 || coded.1 == 0 { (track.width, track.height) } else { coded };
            let coded = (coded.0 as u32, coded.1 as u32);
            let (rotation, pixel_aspect) = if kind == StreamKind::Video {
                let m = &trak.tkhd.matrix;
                let shown = (trak.tkhd.width.value() as f64, trak.tkhd.height.value() as f64);
                (rotation(m.a, m.b), velo_core::pixel_aspect(coded, shown))
            } else {
                (0, 1.0)
            };
            let lang = trak.mdia.mdhd.language.clone();
            streams.push(StreamInfo {
                index,
                kind,
                codec,
                extradata,
                width: coded.0,
                height: coded.1,
                sample_rate,
                channels,
                language: (lang != "und" && !lang.is_empty()).then_some(lang),
                title: None,
                default: true,
                rotation,
                pixel_aspect,
            });
            tracks.push(TrackState { samples: track.samples.iter().map(Sample::from).collect(), timescale: track.timescale, cursor: 0 });
        }

        Ok(Self { file, size, streams, tracks, duration, video })
    }

    fn next_track(&self) -> Option<usize> {
        // Interleave by decode time so the reader walks the file roughly in order.
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.samples.get(t.cursor).map(|s| (i, us(s.dts, t.timescale))))
            .min_by_key(|&(_, dts)| dts)
            .map(|(i, _)| i)
    }
}

impl Demuxer for Mp4Demuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn duration(&self) -> Option<Micros> {
        self.duration
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(i) = self.next_track() else { return Ok(None) };
        let t = &mut self.tracks[i];
        let s = t.samples[t.cursor];
        t.cursor += 1;
        // A damaged index can claim any size: check before allocating.
        if s.offset.saturating_add(s.size as u64) > self.size {
            return Err(Error::Malformed("mp4: sample past the end of the file".into()));
        }
        let mut data = vec![0u8; s.size as usize];
        self.file.read_exact_at(&mut data, s.offset)?;
        Ok(Some(Packet {
            stream: i,
            pts: us(s.pts(), t.timescale),
            dts: us(s.dts, t.timescale),
            duration: us(s.duration as i64, t.timescale),
            keyframe: s.sync,
            data,
        }))
    }

    fn keyframes(&self) -> Vec<Micros> {
        let Some(v) = self.video else { return Vec::new() };
        let t = &self.tracks[v];
        let mut k: Vec<Micros> =
            t.samples.iter().filter(|s| s.sync).map(|s| us(s.pts(), t.timescale)).collect();
        k.sort_unstable();
        k
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        // Land on the last video sync sample at or before the target; every
        // other track resumes at the same decode time.
        let start = match self.video {
            Some(v) => {
                let t = &mut self.tracks[v];
                let ts = t.timescale;
                let idx = t
                    .samples
                    .iter()
                    .rposition(|s| s.sync && us(s.pts(), ts) <= to)
                    .unwrap_or(0);
                t.cursor = idx;
                t.samples.get(idx).map_or(0, |s| us(s.dts, ts))
            }
            None => to,
        };
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if Some(i) == self.video {
                continue;
            }
            let ts = t.timescale;
            t.cursor = t.samples.partition_point(|s| us(s.dts, ts) < start);
        }
        Ok(self
            .video
            .and_then(|v| {
                let t = &self.tracks[v];
                t.samples.get(t.cursor).map(|s| us(s.pts(), t.timescale))
            })
            .unwrap_or(start))
    }
}

#[cfg(test)]
mod tests {
    use super::rotation;

    #[test]
    fn matrix_to_rotation() {
        let one = 1 << 16;
        assert_eq!(rotation(one, 0), 0);
        assert_eq!(rotation(0, one), 90);
        assert_eq!(rotation(-one, 0), 180);
        assert_eq!(rotation(0, -one), 270);
        assert_eq!(rotation(0, 0), 0);
    }
}
