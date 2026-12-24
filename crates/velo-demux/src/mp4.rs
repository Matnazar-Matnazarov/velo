//! MP4 / MOV (ISO base media). Only the index (`moov`) is parsed up front;
//! sample data is read on demand with positioned reads.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use velo_core::{Codec, Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};
use re_mp4::{MoofBox, MoovBox, ReadBox, StsdBoxContent, TrackKind, TrexBox, TrunBox};

use crate::read_exact_at;
use crate::samples::{Pieces, Sample, Samples, Table};

struct TrackState {
    samples: Samples,
    timescale: u64,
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

/// What an `mp4a` track really holds: despite the name not always AAC. The
/// numbers are registered at mp4ra.org.
fn mp4a_codec(object_type: Option<u8>) -> Codec {
    match object_type {
        None | Some(0x40 | 0x66..=0x68) => Codec::Aac,
        // MPEG audio of version 2 and 1.
        Some(0x69 | 0x6b) => Codec::Mp3,
        _ => Codec::Unknown,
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

/// A box in memory, for the parser. A damaged box may say that it is empty or
/// smaller than its own header, which sends the parser back to where it was,
/// for ever; so there is a limit to how much it may read.
struct Contents {
    bytes: Cursor<Vec<u8>>,
    /// Reads, seeks and bytes until the box is given up on.
    left: u64,
}

impl Contents {
    fn new(bytes: Vec<u8>) -> Self {
        // The parser goes over a sound box about once.
        let left = bytes.len() as u64 * 8 + (64 << 10);
        Self { bytes: Cursor::new(bytes), left }
    }

    fn len(&self) -> u64 {
        self.bytes.get_ref().len() as u64
    }

    fn spend(&mut self, work: usize) -> io::Result<()> {
        self.left = self
            .left
            .checked_sub(work as u64 + 1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "boxes that go round in circles"))?;
        Ok(())
    }
}

impl Read for Contents {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.spend(buf.len())?;
        self.bytes.read(buf)
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.spend(buf.len())?;
        self.bytes.read_exact(buf)
    }
}

impl Seek for Contents {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.spend(0)?;
        self.bytes.seek(to)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        self.bytes.stream_position()
    }
}

/// A box at the top level of the file.
struct TopBox {
    name: [u8; 4],
    at: u64,
    /// Bytes of its header.
    header: u64,
    len: u64,
}

impl TopBox {
    /// Its contents, after eight bytes in place of the header: the parser
    /// looks back at where that would be.
    fn read(&self, file: &File) -> Option<Contents> {
        if self.len > 256 << 20 {
            return None;
        }
        let mut buf = vec![0u8; 8 + (self.len - self.header) as usize];
        read_exact_at(file, &mut buf[8..], self.at + self.header).ok()?;
        let mut c = Contents::new(buf);
        c.bytes.set_position(8);
        Some(c)
    }
}

/// The boxes of the file, up to one that is damaged or cut off.
fn top_boxes(file: &File, size: u64) -> impl Iterator<Item = TopBox> + '_ {
    let mut at = 0u64;
    std::iter::from_fn(move || {
        if at.checked_add(8)? > size {
            return None;
        }
        let mut h = [0u8; 16];
        read_exact_at(file, &mut h[..8], at).ok()?;
        let mut len = u32::from_be_bytes(h[..4].try_into().ok()?) as u64;
        let mut header = 8;
        if len == 1 {
            read_exact_at(file, &mut h[8..16], at + 8).ok()?;
            len = u64::from_be_bytes(h[8..16].try_into().ok()?);
            header = 16;
        } else if len == 0 {
            len = size - at;
        }
        if len < header || at.checked_add(len)? > size {
            return None;
        }
        let found = TopBox { name: h[4..8].try_into().ok()?, at, header, len };
        at += len;
        Some(found)
    })
}

/// Adds the samples of a fragment that starts at `start` in the file.
fn add_fragment(moof: &MoofBox, start: u64, trexs: &[TrexBox], tracks: &mut HashMap<u32, Pieces>) {
    // Where the data of the run before this one ended.
    let mut end = 0u64;
    for traf in &moof.trafs {
        let head = &traf.tfhd;
        let Some(pieces) = tracks.get_mut(&head.track_id) else { continue };
        let usual = trexs.iter().find(|t| t.track_id == head.track_id);
        let duration = head.default_sample_duration.or(usual.map(|t| t.default_sample_duration)).unwrap_or(0);
        let size = head.default_sample_size.or(usual.map(|t| t.default_sample_size)).unwrap_or(0);
        let flags = head.default_sample_flags.or(usual.map(|t| t.default_sample_flags)).unwrap_or(0);
        for (n, trun) in traf.truns.iter().enumerate() {
            let has = |flag: u32| trun.flags & flag != 0;
            if n == 0 {
                let base = head.base_data_offset.unwrap_or(start);
                end = base.saturating_add_signed(trun.data_offset.unwrap_or(0) as i64);
            }
            // No fragment is that long; a damaged one may say so.
            for i in 0..trun.sample_count.min(1 << 20) as usize {
                let own = |v: &[u32], usual: u32| v.get(i).copied().unwrap_or(usual);
                let flags = if has(TrunBox::FLAG_SAMPLE_FLAGS) {
                    own(&trun.sample_flags, flags)
                } else if i == 0 && has(TrunBox::FLAG_FIRST_SAMPLE_FLAGS) {
                    trun.first_sample_flags.unwrap_or(flags)
                } else {
                    flags
                };
                let dts = match pieces.end() {
                    Some((_, dts)) => dts,
                    None => traf.tfdt.as_ref().map_or(0, |t| t.base_media_decode_time as i64),
                };
                let cts_offset = if has(TrunBox::FLAG_SAMPLE_CTS) { trun.sample_cts.get(i).copied().unwrap_or(0) } else { 0 };
                let size = own(&trun.sample_sizes, size);
                pieces.push(Sample {
                    offset: end,
                    dts,
                    size,
                    cts_offset: cts_offset as i32,
                    duration: own(&trun.sample_durations, duration),
                    // The flag says that it is not a keyframe.
                    sync: flags >> 16 & 1 == 0,
                });
                end = end.saturating_add(size as u64);
            }
        }
    }
}

/// Finds the Opus sample entry's `dOps` box in `moov` and rebuilds the
/// `OpusHead` header decoders expect (as Ogg and Matroska carry it).
/// Returns (OpusHead, channels, input sample rate).
fn opus_head(moov: &[u8]) -> Option<(Vec<u8>, u16, u32)> {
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
        let malformed = |e: re_mp4::Error| Error::Malformed(format!("mp4: {e}"));
        // A damaged file may be full of empty boxes, hence the limit.
        let mut raw_moov = top_boxes(&file, size)
            .take(100_000)
            .find(|b| &b.name == b"moov")
            .and_then(|b| b.read(&file))
            .ok_or_else(|| Error::Malformed("mp4: no index (moov)".into()))?;
        let whole = raw_moov.len();
        let mut moov = MoovBox::read_box(&mut raw_moov, whole).map_err(malformed)?;
        let raw_moov = raw_moov.bytes.into_inner();
        // Files recorded in fragments continue the index all over the file.
        let mut fragments: HashMap<u32, Pieces> = HashMap::new();
        if let Some(mvex) = &moov.mvex {
            for trak in &moov.traks {
                // Some have the beginning in the usual tables.
                let stbl = trak.mdia.minf.stbl.clone();
                let mut start = Samples::table(Table::new(stbl, trak.mdia.mdhd.duration));
                let mut pieces = Pieces::default();
                std::iter::from_fn(|| start.next()).for_each(|s| pieces.push(s));
                fragments.insert(trak.tkhd.track_id, pieces);
            }
            for b in top_boxes(&file, size).filter(|b| &b.name == b"moof") {
                let Some(mut raw) = b.read(&file) else { break };
                let whole = raw.len();
                match MoofBox::read_box(&mut raw, whole) {
                    Ok(moof) => add_fragment(&moof, b.at, &mvex.trexs, &mut fragments),
                    Err(e) => {
                        log::warn!("mp4: the rest of the file is damaged: {e}");
                        break;
                    }
                }
            }
        }
        moov.traks.sort_by_key(|t| t.tkhd.track_id);

        let mut streams = Vec::new();
        let mut tracks = Vec::new();
        let mut video = None;
        let mut duration: Option<Micros> = None;

        for trak in &mut moov.traks {
            let stsd = &trak.mdia.minf.stbl.stsd;
            let content = &stsd.contents;
            let (kind, codec) = match (stsd.kind(), content) {
                (Some(TrackKind::Video), StsdBoxContent::Avc1(_)) => (StreamKind::Video, Codec::H264),
                (Some(TrackKind::Video), StsdBoxContent::Hev1(_) | StsdBoxContent::Hvc1(_)) => {
                    (StreamKind::Video, Codec::Hevc)
                }
                (Some(TrackKind::Video), StsdBoxContent::Vp08(_)) => (StreamKind::Video, Codec::Vp8),
                (Some(TrackKind::Video), StsdBoxContent::Vp09(_)) => (StreamKind::Video, Codec::Vp9),
                (Some(TrackKind::Video), StsdBoxContent::Av01(_)) => (StreamKind::Video, Codec::Av1),
                (Some(TrackKind::Audio), StsdBoxContent::Mp4a(a)) => {
                    let kind = a.esds.as_ref().map(|e| e.es_desc.dec_config.object_type_indication);
                    (StreamKind::Audio, mp4a_codec(kind))
                }
                // re_mp4 does not know Opus and leaves such tracks without a kind.
                (_, StsdBoxContent::Unknown(f)) if f.value == *b"Opus" => {
                    (StreamKind::Audio, Codec::Opus)
                }
                (_, StsdBoxContent::Tx3g(_)) => (StreamKind::Subtitle, Codec::MovText),
                (Some(TrackKind::Video), _) => (StreamKind::Video, Codec::Unknown),
                (Some(TrackKind::Audio), _) => (StreamKind::Audio, Codec::Unknown),
                _ => continue,
            };

            let raw = match content {
                StsdBoxContent::Av01(c) => Some(c.av1c.raw.clone()),
                StsdBoxContent::Avc1(c) => Some(c.avcc.raw.clone()),
                StsdBoxContent::Hev1(c) | StsdBoxContent::Hvc1(c) => Some(c.hvcc.raw.clone()),
                StsdBoxContent::Vp08(c) => Some(c.vpcc.raw.clone()),
                StsdBoxContent::Vp09(c) => Some(c.vpcc.raw.clone()),
                _ => None,
            };
            let (extradata, sample_rate, channels) = match content {
                // Only AAC describes itself there.
                StsdBoxContent::Mp4a(a) => {
                    let asc = a.esds.as_ref().filter(|_| codec == Codec::Aac).map(|e| {
                        let d = &e.es_desc.dec_config.dec_specific;
                        aac_config(d.profile, d.freq_index, d.chan_conf)
                    });
                    (
                        asc.map_or(Extradata::None, Extradata::AudioSpecificConfig),
                        a.samplerate.value() as u32,
                        a.channelcount,
                    )
                }
                _ if codec == Codec::Opus => match opus_head(&raw_moov) {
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
            let timescale = trak.mdia.mdhd.timescale as u64;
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
            let coded = if coded.0 == 0 || coded.1 == 0 { (trak.tkhd.width.value(), trak.tkhd.height.value()) } else { coded };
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
            let ticks = trak.mdia.mdhd.duration;
            let samples = match fragments.remove(&trak.tkhd.track_id) {
                // Nothing can play these; raw sound would be a sample for
                // every few bytes.
                _ if codec == Codec::Unknown => Samples::pieces(Pieces::default()),
                Some(mut p) => {
                    p.finish();
                    Samples::pieces(p)
                }
                None => Samples::table(Table::new(std::mem::take(&mut trak.mdia.minf.stbl), ticks)),
            };
            let ticks = if ticks == 0 { samples.end() } else { ticks };
            let d = us(ticks.try_into().unwrap_or(i64::MAX), timescale);
            duration = Some(duration.map_or(d, |x| x.max(d)));
            tracks.push(TrackState { samples, timescale });
        }

        Ok(Self { file, size, streams, tracks, duration, video })
    }

    fn next_track(&self) -> Option<usize> {
        // Interleave by decode time so the reader walks the file roughly in order.
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.samples.next_dts().map(|dts| (i, us(dts, t.timescale))))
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
        let Some(s) = t.samples.next() else { return Ok(None) };
        // A damaged index can claim any size: check before allocating.
        if s.offset.saturating_add(s.size as u64) > self.size {
            return Err(Error::Malformed("mp4: sample past the end of the file".into()));
        }
        let mut data = vec![0u8; s.size as usize];
        read_exact_at(&self.file, &mut data, s.offset)?;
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
        t.samples.keyframes().into_iter().map(|k| us(k, t.timescale)).collect()
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        // Land on the last video sync sample at or before the target; every
        // other track resumes at the same decode time.
        let start = match self.video {
            Some(v) => {
                let t = &mut self.tracks[v];
                let ts = t.timescale;
                t.samples.seek_keyframe(|pts| us(pts, ts) <= to);
                t.samples.next_dts().map_or(0, |dts| us(dts, ts))
            }
            None => to,
        };
        for (i, t) in self.tracks.iter_mut().enumerate() {
            if Some(i) == self.video {
                continue;
            }
            let ts = t.timescale;
            t.samples.seek_dts(|dts| us(dts, ts) < start);
        }
        Ok(self
            .video
            .and_then(|v| {
                let t = &self.tracks[v];
                t.samples.next_pts().map(|pts| us(pts, t.timescale))
            })
            .unwrap_or(start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use re_mp4::Mp4;
    use std::path::PathBuf;

    #[test]
    fn matrix_to_rotation() {
        let one = 1 << 16;
        assert_eq!(rotation(one, 0), 0);
        assert_eq!(rotation(0, one), 90);
        assert_eq!(rotation(-one, 0), 180);
        assert_eq!(rotation(0, -one), 270);
        assert_eq!(rotation(0, 0), 0);
    }

    /// MP3 taken for AAC was a film without sound.
    #[test]
    fn mp4a_is_not_always_aac() {
        assert_eq!([None, Some(0x40), Some(0x67)].map(mp4a_codec), [Codec::Aac; 3]);
        assert_eq!([0x69, 0x6b].map(|t| mp4a_codec(Some(t))), [Codec::Mp3; 2]);
        // AC-3 and DTS.
        assert_eq!([0xa5, 0xa9].map(|t| mp4a_codec(Some(t))), [Codec::Unknown; 2]);
    }

    /// Boxes too small for their own header used to be read for ever.
    #[test]
    fn boxes_that_go_nowhere_are_refused() {
        let path = std::env::temp_dir().join(format!("velo-circles-{}.mp4", std::process::id()));
        for (name, size) in [(b"free", 0u32), (b"free", 4), (b"trak", 0), (b"udta", 0), (b"meta", 7)] {
            let mut file = 24u32.to_be_bytes().to_vec();
            file.extend(b"moov");
            file.extend(size.to_be_bytes());
            file.extend(name);
            file.extend([0; 8]);
            std::fs::write(&path, &file).unwrap();
            let opened = Mp4Demuxer::open(File::open(&path).unwrap());
            assert!(opened.is_err(), "{} {size}", String::from_utf8_lossy(name));
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// The tables give the samples that `re_mp4` writes out in full.
    #[test]
    fn same_samples_as_the_library() {
        let mut files: Vec<PathBuf> = ["h264_high", "h264_base", "hevc", "tracks", "rotated", "anamorphic", "h264_1080p_30s"]
            .map(|n| format!("/var/tmp/velo-fixtures/{n}.mp4").into())
            .to_vec();
        files.extend(std::env::var_os("VELO_CHECK_MP4").map(PathBuf::from));
        for path in files {
            let Ok(file) = File::open(&path) else {
                eprintln!("skip {}", path.display());
                continue;
            };
            let size = file.metadata().unwrap().len();
            let mp4 = Mp4::read(std::io::BufReader::new(&file), size).unwrap();
            let mut ours = Mp4Demuxer::open(File::open(&path).unwrap()).unwrap();
            assert_eq!(ours.tracks.len(), mp4.tracks().len(), "a file with only known tracks is needed");
            for ((id, track), ours) in mp4.tracks().iter().zip(&mut ours.tracks) {
                let ours = &mut ours.samples;
                for (i, s) in track.samples.iter().enumerate() {
                    assert_eq!(ours.next(), Some(Sample::from(s)), "{} track {id} sample {i}", path.display());
                }
                assert_eq!(ours.next(), None);
            }
        }
    }
}
