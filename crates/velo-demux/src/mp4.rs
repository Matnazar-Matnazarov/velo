//! MP4 / MOV (ISO base media). Only the index (`moov`) is parsed up front;
//! sample data is read on demand with positioned reads.

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use velo_core::{Chapter, Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, PcmFormat, Result, StreamInfo, StreamKind};
use re_mp4::{MoofBox, MoovBox, ReadBox, StsdBoxContent, TrackKind, TrakBox, TrexBox, TrunBox};

use crate::mend::{self, boxes};
use crate::{Source, chapters};
use crate::samples::{Pieces, Sample, Samples, Table};

struct TrackState {
    /// Its number in the file.
    id: u32,
    samples: Samples,
    timescale: u64,
    /// Added to its times, to start together with the picture.
    shift: Micros,
}

impl TrackState {
    fn time(&self, ticks: i64) -> Micros {
        us(ticks, self.timescale) + self.shift
    }
}

pub struct Mp4Demuxer {
    file: Source,
    size: u64,
    streams: Vec<StreamInfo>,
    tracks: Vec<TrackState>,
    duration: Option<Micros>,
    video: Option<usize>,
    /// Chapters as far as the index has them, and where the names of others
    /// are: those are only read when somebody asks.
    chapters: Vec<Chapter>,
    titles: Vec<(Micros, Sample)>,
    /// A picture could not be read: those up to the next keyframe build on it.
    lost: bool,
    /// Samples that could not be read since the last one that could.
    failed: u32,
    /// Where to look for the next fragment, if the file is still being sent.
    next: Option<u64>,
    /// What fragments do not say.
    usual: Vec<TrexBox>,
}

fn us(t: i64, timescale: u64) -> Micros {
    (t as i128 * 1_000_000 / timescale.max(1) as i128) as Micros
}

/// When the media of a track begins, by its edit list: files put a pause
/// before it, or leave out what encoders need for a start (20 to 50 ms of
/// sound) or what lies before a cut.
fn edited(trak: &TrakBox, movie_timescale: u64) -> Micros {
    let edits = trak.edts.as_ref().and_then(|e| e.elst.as_ref());
    let mut pause = 0;
    for e in edits.map_or(&[][..], |e| &e.entries) {
        // -1, in 32 or 64 bits, is a pause.
        if e.media_time == u64::MAX || e.media_time == u32::MAX as u64 {
            pause += us(e.segment_duration.try_into().unwrap_or(0), movie_timescale);
            continue;
        }
        return pause - us(e.media_time.try_into().unwrap_or(0), trak.mdia.mdhd.timescale as u64);
    }
    0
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
        Some(0xa5) => Codec::Ac3,
        Some(0xa6) => Codec::Eac3,
        // DTS and the two kinds of DTS-HD.
        Some(0xa9..=0xab) => Codec::Dts,
        _ => Codec::Unknown,
    }
}

/// Sound that `re_mp4` leaves without a kind, by the name of its sample entry.
fn sound_codec(name: &[u8; 4]) -> Option<Codec> {
    Some(match name {
        b"Opus" => Codec::Opus,
        b"fLaC" => Codec::Flac,
        b".mp3" => Codec::Mp3,
        b"ac-3" => Codec::Ac3,
        b"ec-3" => Codec::Eac3,
        b"dtsc" | b"dtsh" | b"dtsl" => Codec::Dts,
        b"mlpa" => Codec::TrueHd,
        b"sowt" | b"twos" | b"raw " | b"in24" | b"in32" | b"fl32" | b"fl64" | b"lpcm" | b"ipcm" | b"fpcm" => Codec::Pcm,
        _ => return None,
    })
}

/// Tag and contents of the MPEG-4 descriptor at the start of `b`.
fn descriptor(b: &[u8]) -> Option<(u8, &[u8])> {
    let mut len = 0usize;
    for i in 1..5 {
        let v = *b.get(i)?;
        len = len << 7 | (v & 0x7f) as usize;
        if v & 0x80 == 0 {
            return Some((b[0], b.get(i + 1..i + 1 + len)?));
        }
    }
    None
}

/// The sample entry of a track, after its name; what it can tell is mostly
/// about sound.
struct Entry<'a>(&'a [u8]);

impl<'a> Entry<'a> {
    /// `moov` is the contents of that box.
    fn of(moov: &'a [u8], track: u32) -> Option<Self> {
        let inner = |b: &'a [u8], name: &[u8; 4]| boxes(b).find(|b| b.0 == name).map(|b| b.1);
        let trak = boxes(moov).filter(|b| b.0 == b"trak").map(|b| b.1).find(|trak| {
            let id = inner(trak, b"tkhd").and_then(|h| {
                let at = if *h.first()? == 1 { 20 } else { 12 };
                h.get(at..at + 4)
            });
            id == Some(&track.to_be_bytes()[..])
        })?;
        let stsd = [b"mdia", b"minf", b"stbl", b"stsd"].into_iter().try_fold(trak, inner)?;
        boxes(stsd.get(8..)?).next().map(|b| Self(b.1))
    }

    fn u16(&self, at: usize) -> u16 {
        self.0.get(at..at + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&self, at: usize) -> u32 {
        (self.u16(at) as u32) << 16 | self.u16(at + 2) as u32
    }

    /// QuickTime has a second version of the entry for high rates and many
    /// channels.
    fn is_long(&self) -> bool {
        self.u16(8) == 2
    }

    fn channels(&self) -> u16 {
        if self.is_long() { self.u32(40).try_into().unwrap_or(0) } else { self.u16(16) }
    }

    fn rate(&self) -> u32 {
        if self.is_long() {
            f64::from_bits((self.u32(32) as u64) << 32 | self.u32(36) as u64) as u32
        } else {
            // The rate of TrueHD is written without a fraction.
            match self.u32(24) {
                whole @ 1..=0xffff => whole,
                r => r >> 16,
            }
        }
    }

    /// What follows the name of a box somewhere in the entry.
    fn find(&self, name: &[u8; 4]) -> Option<&'a [u8]> {
        let at = self.0.windows(4).position(|w| w == name)?;
        self.0.get(at + 4..)
    }

    /// The colours of a picture.
    fn codes(&self) -> Option<Codes> {
        let (_, b) = boxes(self.0.get(mend::PICTURE..)?).find(|b| b.0 == b"colr")?;
        let code = |at: usize| b.get(at..at + 2).map(|c| c[1]);
        // Others hold a profile of the kind printers have.
        let ranged = match b.get(..4)? {
            b"nclx" => true,
            b"nclc" => false,
            _ => return None,
        };
        let full_range = b.get(10).filter(|_| ranged).map(|f| f & 0x80 != 0);
        Some(Codes { primaries: code(4)?, transfer: code(6)?, matrix: code(8)?, full_range })
    }

    /// What the box "esds" says about a decoder: the number of its codec, twelve
    /// bytes about sizes and rates, then what else it needs.
    fn decoder(&self) -> Option<&'a [u8]> {
        let (3, stream) = descriptor(self.find(b"esds")?.get(4..)?)? else { return None };
        let flags = *stream.get(2)?;
        let mut at = 3 + 2 * (flags >> 7) as usize;
        if flags & 0x40 != 0 {
            at += 1 + *stream.get(at)? as usize;
        }
        at += 2 * (flags >> 5 & 1) as usize;
        let (4, decoder) = descriptor(stream.get(at..)?)? else { return None };
        Some(decoder)
    }

    /// The AudioSpecificConfig, which describes AAC in full.
    fn aac_config(&self) -> Option<Vec<u8>> {
        let (5, config) = descriptor(self.decoder()?.get(13..)?)? else { return None };
        (config.len() >= 2).then(|| config.to_vec())
    }

    /// Whether this is video of MPEG-2 or MPEG-1, by the name of the entry.
    /// QuickTime has one for every size and rate that cameras write.
    fn is_mpeg2(&self, name: &[u8; 4]) -> bool {
        match name {
            b"mp4v" => matches!(self.decoder().and_then(|d| d.first()), Some(0x60..=0x65 | 0x6a)),
            b"m2v1" | b"mp2v" | b"mpg2" | b"mpeg" | b"m1v1" | b"mp1v" | b"mpg1" => true,
            _ => matches!(&name[..3], b"hdv" | b"xdv" | b"xd5"),
        }
    }

    /// The stream information of FLAC, without the header before it.
    fn flac_info(&self) -> Option<Vec<u8>> {
        self.find(b"dfLa")?.get(8..42).map(<[u8]>::to_vec)
    }

    fn pcm(&self, name: &[u8; 4]) -> PcmFormat {
        let bits = if self.is_long() { self.u32(48) as u16 } else { self.u16(18) };
        let big_endian = self.find(b"enda").is_none_or(|b| b.get(..2) != Some(&[0, 1]));
        let int = |bits, big_endian| PcmFormat { bits, big_endian, float: false, signed: true };
        match name {
            b"sowt" => int(bits, false),
            b"twos" => int(bits, true),
            b"raw " => PcmFormat { signed: false, ..int(bits, true) },
            b"in24" => int(24, big_endian),
            b"in32" => int(32, big_endian),
            b"fl32" => PcmFormat { float: true, ..int(32, big_endian) },
            b"fl64" => PcmFormat { float: true, ..int(64, big_endian) },
            b"lpcm" => {
                let flags = self.u32(52);
                PcmFormat { bits, float: flags & 1 != 0, big_endian: flags & 2 != 0, signed: flags & 4 != 0 }
            }
            _ => {
                let about = self.find(b"pcmC").and_then(|b| b.get(4..6)).unwrap_or(&[0, 16]);
                PcmFormat { float: name == b"fpcm", ..int(about[1] as u16, about[0] & 1 == 0) }
            }
        }
    }
}

fn vpcc_codes(b: &re_mp4::VpccBox) -> Codes {
    Codes {
        primaries: b.color_primaries,
        transfer: b.transfer_characteristics,
        matrix: b.matrix_coefficients,
        full_range: Some(b.video_full_range_flag),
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
    fn read(&self, file: &Source) -> Option<Contents> {
        if self.len > 256 << 20 {
            return None;
        }
        let mut buf = vec![0u8; 8 + (self.len - self.header) as usize];
        file.read_exact_at(&mut buf[8..], self.at + self.header).ok()?;
        let mut c = Contents::new(buf);
        c.bytes.set_position(8);
        Some(c)
    }
}

/// Reads a box with the parser. A size that does not fit what is in the box
/// makes it ask for all the memory there could be, which is a panic.
fn parse<T>(c: &mut Contents, read: impl FnOnce(&mut Contents, u64) -> re_mp4::Result<T>) -> Result<T> {
    let whole = c.len();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(c, whole)))
        .map_err(|_| Error::Malformed("mp4: a box with an impossible size".into()))?
        .map_err(|e| Error::Malformed(format!("mp4: {e}")))
}

/// Reads the index: `raw` is the box, with eight bytes in place of its header.
/// Also returns the bytes it was read from in the end, as damaged parts are
/// mended or left out.
fn index(raw: Vec<u8>) -> Result<(MoovBox, Vec<u8>)> {
    let read = |raw: Vec<u8>| {
        let mut c = Contents::new(raw);
        c.bytes.set_position(8);
        (parse(&mut c, |c, size| MoovBox::read_box(c, size)), c.bytes.into_inner())
    };
    let boxed = |contents: Vec<u8>| [vec![0; 8], contents].concat();
    let (error, raw) = if mend::is_needed(&raw[8..]) {
        log::info!("mp4: the header lacks what the decoder needs, looking for it in the pictures");
        (None, raw)
    } else {
        match read(raw) {
            (Ok(moov), raw) => return Ok((moov, raw)),
            (Err(e), raw) => (Some(e), raw),
        }
    };
    let (error, mended) = match read(boxed(mend::index(&raw[8..]))) {
        (Ok(moov), mended) => return Ok((moov, mended)),
        (Err(e), mended) => (error.unwrap_or(e), mended),
    };
    // The other tracks can do without the one that is damaged.
    let mut left = 0;
    let rest = mend::without_tracks(&mended[8..], |trak| {
        let mut c = Contents::new(boxed(trak.to_vec()));
        c.bytes.set_position(8);
        let read = parse(&mut c, |c, size| TrakBox::read_box(c, size));
        left += read.is_ok() as usize;
        read.inspect_err(|e| log::warn!("track left out: {e}")).is_ok()
    });
    if left == 0 {
        return Err(error);
    }
    let (moov, rest) = read(boxed(rest));
    Ok((moov.map_err(|_| error)?, rest))
}

/// The boxes of the file, up to one that is damaged or cut off.
fn top_boxes(file: &Source, size: u64, mut at: u64) -> impl Iterator<Item = TopBox> + '_ {
    std::iter::from_fn(move || {
        if at.checked_add(8)? > size {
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
        if len < header || at.checked_add(len)? > size {
            return None;
        }
        let found = TopBox { name: h[4..8].try_into().ok()?, at, header, len };
        at += len;
        Some(found)
    })
}

/// Where the data of a fragment ends. Once that has been read, nobody can go
/// back there in a file that is still being sent.
fn behind(file: &Source, size: u64, moof: &TopBox) -> Option<u64> {
    let data = top_boxes(file, size, moof.at + moof.len).find(|b| &b.name == b"mdat")?;
    Some(data.at + data.len)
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

/// Rebuilds from a `dOps` box the `OpusHead` header decoders expect (as Ogg and Matroska carry it).
/// Returns (OpusHead, channels, input sample rate).
fn opus_head(d: &[u8]) -> Option<(Vec<u8>, u16, u32)> {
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

/// `size` is that of the file.
fn read_sample(file: &Source, size: u64, s: &Sample) -> Result<Vec<u8>> {
    // A damaged index can claim any size: check before allocating.
    if s.offset.saturating_add(s.size as u64) > size {
        return Err(Error::Malformed("mp4: sample past the end of the file".into()));
    }
    let mut data = vec![0u8; s.size as usize];
    file.read_exact_at(&mut data, s.offset)?;
    Ok(data)
}

impl Mp4Demuxer {
    pub fn open(file: Source) -> Result<Self> {
        let size = file.size()?;
        // A damaged file may be full of empty boxes, hence the limit.
        let raw_moov = top_boxes(&file, size, 0)
            .take(100_000)
            .find(|b| &b.name == b"moov")
            .and_then(|b| b.read(&file))
            .ok_or_else(|| Error::Malformed("mp4: no index (moov)".into()))?;
        let (mut moov, raw_moov) = index(raw_moov.bytes.into_inner())?;
        // Files recorded in fragments continue the index all over the file.
        let mut fragments: HashMap<u32, Pieces> = HashMap::new();
        let mut next = None;
        if let Some(mvex) = &moov.mvex {
            for trak in &moov.traks {
                // Some have the beginning in the usual tables.
                let stbl = trak.mdia.minf.stbl.clone();
                let mut start = Samples::table(Table::new(stbl, trak.mdia.mdhd.duration));
                let mut pieces = Pieces::default();
                std::iter::from_fn(|| start.next()).for_each(|s| pieces.push(s));
                fragments.insert(trak.tkhd.track_id, pieces);
            }
            for b in top_boxes(&file, size, 0).filter(|b| &b.name == b"moof") {
                let Some(mut raw) = b.read(&file) else { break };
                match parse(&mut raw, |c, size| MoofBox::read_box(c, size)) {
                    Ok(moof) => add_fragment(&moof, b.at, &mvex.trexs, &mut fragments),
                    Err(e) => {
                        log::warn!("mp4: the rest of the file is damaged: {e}");
                        break;
                    }
                }
                // The others are not there yet.
                if file.is_endless() {
                    next = behind(&file, size, &b);
                    break;
                }
            }
        }
        let usual = moov.mvex.take().map_or_else(Vec::new, |m| m.trexs);
        moov.traks.sort_by_key(|t| t.tkhd.track_id);

        let mut streams = Vec::new();
        let mut tracks = Vec::new();
        let mut video = None;
        let mut duration: Option<Micros> = None;
        let movie_timescale = moov.mvhd.timescale as u64;
        // Where the picture starts, which is taken for 0.
        let mut picture = 0;
        let index_bytes = raw_moov.get(8..).unwrap_or_default();
        let of_chapters = chapters::tracks(index_bytes);
        let mut titles = Vec::new();

        for trak in &mut moov.traks {
            if of_chapters.contains(&trak.tkhd.track_id) {
                let shift = edited(trak, movie_timescale);
                let table = Table::new(std::mem::take(&mut trak.mdia.minf.stbl), trak.mdia.mdhd.duration);
                let mut samples = Samples::table(table);
                // There may be a second one, of pictures.
                if titles.is_empty() && matches!(&trak.mdia.hdlr.handler_type.value, b"text" | b"sbtl") {
                    let all = std::iter::from_fn(|| samples.next()).take(chapters::MOST);
                    titles.extend(all.map(|s| (us(s.dts, trak.mdia.mdhd.timescale as u64) + shift, s)));
                }
                continue;
            }
            let stsd = &trak.mdia.minf.stbl.stsd;
            let content = &stsd.contents;
            // The parser looks at eight bytes before the contents.
            let entry = Entry::of(index_bytes, trak.tkhd.track_id).unwrap_or(Entry(&[]));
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
                (_, StsdBoxContent::Unknown(f)) if let Some(codec) = sound_codec(&f.value) => (StreamKind::Audio, codec),
                (_, StsdBoxContent::Unknown(f)) if entry.is_mpeg2(&f.value) => (StreamKind::Video, Codec::Mpeg2),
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
                    let asc = a.esds.as_ref().filter(|_| codec == Codec::Aac).and_then(|e| {
                        let d = &e.es_desc.dec_config.dec_specific;
                        // There is no kind 0: the file does not say, and the
                        // decoder goes by the rate and the channels.
                        let read = (d.profile > 0).then(|| aac_config(d.profile, d.freq_index, d.chan_conf));
                        entry.aac_config().or(read)
                    });
                    (
                        asc.map_or(Extradata::None, Extradata::AudioSpecificConfig),
                        a.samplerate.value() as u32,
                        a.channelcount,
                    )
                }
                _ if codec == Codec::Opus => match entry.find(b"dOps").and_then(opus_head) {
                    Some((head, channels, rate)) => (Extradata::Raw(head), rate, channels),
                    None => (Extradata::None, 48_000, 2),
                },
                StsdBoxContent::Unknown(f) if kind == StreamKind::Audio => {
                    let about = match codec {
                        Codec::Pcm => Extradata::Pcm(entry.pcm(&f.value)),
                        Codec::Flac => entry.flac_info().map_or(Extradata::None, Extradata::Raw),
                        _ => Extradata::None,
                    };
                    (about, entry.rate(), entry.channels())
                }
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
                StsdBoxContent::Unknown(_) if kind == StreamKind::Video => (entry.u16(24), entry.u16(26)),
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
            let codes = match content {
                _ if kind != StreamKind::Video => Codes::default(),
                StsdBoxContent::Vp08(c) => vpcc_codes(&c.vpcc),
                StsdBoxContent::Vp09(c) => vpcc_codes(&c.vpcc),
                _ => Codes::default(),
            };
            let codes = entry.codes().unwrap_or_default().or(codes);
            // Bytes of one moment of sound that is not compressed.
            let moment = match extradata {
                Extradata::Pcm(f) => f.bits as u32 / 8 * channels as u32,
                _ => 0,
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
                codes,
                interlacing: None,
            });
            mend::colours(&mut streams[index]);
            let ticks = trak.mdia.mdhd.duration;
            let mut shift = edited(trak, movie_timescale);
            let samples = match fragments.remove(&trak.tkhd.track_id) {
                // Nothing can play these; raw sound would be a sample for
                // every few bytes.
                _ if codec == Codec::Unknown => Samples::pieces(Pieces::default()),
                Some(mut p) => {
                    p.finish();
                    Samples::pieces(p)
                }
                None => {
                    let table = Table::new(std::mem::take(&mut trak.mdia.minf.stbl), ticks);
                    if video == Some(index) {
                        shift += us(table.earliest(), timescale);
                    }
                    Samples::table(if moment > 0 { table.joined(moment, 1024) } else { table })
                }
            };
            let ticks = if ticks == 0 { samples.end() } else { ticks };
            let d = us(ticks.try_into().unwrap_or(i64::MAX), timescale);
            duration = Some(duration.map_or(d, |x| x.max(d)));
            if video == Some(index) {
                picture = shift;
            }
            let mut samples = samples;
            if kind == StreamKind::Video && mend::lacks_sets(&streams[index]) {
                // They are in the first picture, or not far behind it.
                let mut first = std::iter::from_fn(|| samples.next()).filter(|s| s.sync).take(8);
                first.any(|s| read_sample(&file, size, &s).is_ok_and(|b| mend::from_keyframe(&mut streams[index], &b)));
                samples.restart();
            }
            tracks.push(TrackState { id: trak.tkhd.track_id, samples, timescale, shift });
        }
        for t in &mut tracks {
            // A damaged file may say anything; no real one is off by an hour.
            t.shift = Some(t.shift - picture).filter(|s| s.abs() < 3_600_000_000).unwrap_or(0);
        }

        titles.iter_mut().for_each(|t| t.0 = (t.0 - picture).max(0));
        let chapters = chapters::listed(index_bytes);
        Ok(Self { file, size, streams, tracks, duration, video, chapters, titles, lost: false, failed: 0, next, usual })
    }

    /// When the first sample is to be shown.
    pub(crate) fn first(&self) -> Option<Micros> {
        self.tracks.iter().filter_map(|t| t.samples.next_pts().map(|p| t.time(p))).min()
    }

    /// Takes in the next fragment of a file that is still being sent.
    fn more(&mut self) -> Option<()> {
        let b = top_boxes(&self.file, self.size, self.next?).find(|b| &b.name == b"moof")?;
        self.next = behind(&self.file, self.size, &b);
        let mut pieces: HashMap<u32, Pieces> = self.tracks.iter().map(|t| (t.id, Pieces::default())).collect();
        match parse(&mut b.read(&self.file)?, |c, size| MoofBox::read_box(c, size)) {
            Ok(moof) => add_fragment(&moof, b.at, &self.usual, &mut pieces),
            Err(e) => log::warn!("mp4: a damaged fragment: {e}"),
        }
        for t in &mut self.tracks {
            t.samples = Samples::pieces(pieces.remove(&t.id).unwrap_or_default());
        }
        Some(())
    }

    fn next_track(&self) -> Option<usize> {
        // Interleave by decode time so the reader walks the file roughly in order.
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(i, t)| t.samples.next_dts().map(|dts| (i, t.time(dts))))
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
        // A place on the disk that cannot be read takes a few samples with it;
        // where all fail, the disk is gone.
        const MOST: u32 = 50;
        loop {
            let Some(i) = self.next_track() else {
                match self.more() {
                    Some(()) => continue,
                    None => break,
                }
            };
            let t = &mut self.tracks[i];
            let Some(s) = t.samples.next() else { break };
            let is_video = Some(i) == self.video;
            if is_video && self.lost && !s.sync {
                continue;
            }
            // The file was cut off; the index goes on.
            if s.offset.saturating_add(s.size as u64) > self.size {
                self.lost |= is_video;
                continue;
            }
            let data = match read_sample(&self.file, self.size, &s) {
                Ok(data) => data,
                // Half a piece of a film in pieces, which goes on in another quality.
                Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof && self.file.is_endless() => {
                    self.next = None;
                    break;
                }
                Err(e) if self.failed >= MOST || self.file.is_remote() => return Err(e),
                Err(e) => {
                    log::warn!("mp4: a sample at {} cannot be read: {e}", s.offset);
                    self.failed += 1;
                    self.lost |= is_video;
                    continue;
                }
            };
            self.failed = 0;
            self.lost &= !is_video;
            return Ok(Some(Packet {
                stream: i,
                pts: t.time(s.pts()),
                dts: t.time(s.dts),
                duration: us(s.duration as i64, t.timescale),
                keyframe: s.sync,
                data,
            }));
        }
        Ok(None)
    }

    fn chapters(&self) -> Vec<Chapter> {
        // The list has no more than 255; the track is the better one.
        let read = |(start, s): &(Micros, Sample)| {
            // A name is a few words; anything longer is something else.
            let text = Some(s).filter(|s| s.size < 4096).and_then(|s| read_sample(&self.file, self.size, s).ok())?;
            Some(Chapter { start: *start, title: chapters::title(&text) })
        };
        let mut found: Vec<Chapter> = self.titles.iter().filter_map(read).collect();
        if found.len() < self.chapters.len() {
            found = self.chapters.clone();
        }
        found.sort_by_key(|c| c.start);
        found.dedup_by_key(|c| c.start);
        found
    }

    fn keyframes(&self) -> Vec<Micros> {
        let Some(v) = self.video else { return Vec::new() };
        let t = &self.tracks[v];
        t.samples.keyframes().into_iter().map(|k| t.time(k)).collect()
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        self.lost = false;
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
            let (ts, shift) = (t.timescale, t.shift);
            t.samples.seek_dts(|dts| us(dts, ts) + shift < start);
            // The words that are on there began before.
            if self.streams[i].codec.is_subtitle() {
                t.samples.back();
            }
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
    use std::fs::File;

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
        assert_eq!([0xa5, 0xa6, 0xa9].map(|t| mp4a_codec(Some(t))), [Codec::Ac3, Codec::Eac3, Codec::Dts]);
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
            let opened = Mp4Demuxer::open(File::open(&path).unwrap().into());
            assert!(opened.is_err(), "{} {size}", String::from_utf8_lossy(name));
        }
        std::fs::remove_file(&path).unwrap();
    }

    /// A title in a box shorter than its fixed part used to end the program.
    #[test]
    fn boxes_of_impossible_size_are_refused() {
        let path = std::env::temp_dir().join(format!("velo-short-{}.mp4", std::process::id()));
        let wrap = |name: &[u8], body: Vec<u8>| {
            let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
            b.extend(name);
            b.extend(body);
            b
        };
        let mut data = 12u32.to_be_bytes().to_vec();
        data.extend(b"data");
        data.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
        let list = wrap(b"ilst", wrap(b"\xa9nam", data));
        let handler = wrap(b"hdlr", [&[0; 8][..], b"mdir", &[0; 13]].concat());
        let meta = wrap(b"meta", [vec![0; 4], handler, list].concat());
        std::fs::write(&path, wrap(b"moov", wrap(b"udta", meta))).unwrap();
        let opened = Mp4Demuxer::open(File::open(&path).unwrap().into());
        std::fs::remove_file(&path).unwrap();
        let error = opened.err().unwrap().to_string();
        assert!(error.contains("impossible size"), "{error}");
    }

    /// What is there of a file that was cut off plays to its end.
    #[test]
    fn a_file_that_was_cut_off_plays() {
        let Ok(file) = File::open("/var/tmp/velo-fixtures/chapters.mp4") else {
            return eprintln!("skip chapters.mp4: fixture missing");
        };
        let mut d = Mp4Demuxer::open(file.into()).unwrap();
        d.size = d.size * 6 / 10;
        let video = d.video.unwrap();
        let n = std::iter::from_fn(|| d.read_packet().unwrap()).filter(|p| p.stream == video).count();
        assert!((60..120).contains(&n), "{n} pictures");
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
            let mut ours = Mp4Demuxer::open(File::open(&path).unwrap().into()).unwrap();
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
