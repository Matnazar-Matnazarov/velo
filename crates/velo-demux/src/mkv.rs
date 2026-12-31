//! Matroska / WebM. A library understands the description of the tracks; the
//! packets are read here, for speed and because files are cut off or damaged
//! and have to play all the same.

use std::collections::VecDeque;
use std::io::Cursor;

use matroska_demuxer::{
    Colour, ContentCompAlgo, ContentEncodingValue, DemuxError, MatrixCoefficients, MatroskaFile, Primaries, Range, TrackEntry, TrackType,
    TransferCharacteristics,
};
use velo_core::{Chapter, Codec, Codes, Demuxer, Error, Extradata, Micros, Packet, PcmFormat, Result, StreamInfo, StreamKind};

use crate::Source;
use crate::ebml::{self, Head, Window, element, elements, number, unsigned};
use crate::mend;

/// Sound from this long before the picture a seek lands on is still given out.
const BEFORE: Micros = 50_000;
/// How far to look for a place to go on after damage.
const LOOK: u64 = 256 << 20;
/// No packet is larger.
const LARGEST: u64 = 256 << 20;
/// Without an index of the subtitles, this much before the place of a seek is
/// looked through for those that are still on: seeking has to stay quick.
const SUBTITLES_BACK: (Micros, u64) = (10_000_000, 8 << 20);
/// How long subtitles are on that do not say.
const SUBTITLE: Micros = 3_000_000;

pub struct MkvDemuxer {
    file: Window,
    streams: Vec<StreamInfo>,
    tracks: Vec<Track>,
    /// Nanoseconds per Matroska tick.
    tick_ns: u64,
    duration: Option<Micros>,
    chapters: Vec<Chapter>,
    /// Where the fonts are that came with the subtitles.
    fonts: Vec<(u64, u64)>,
    /// Index of the video in `streams`.
    video: Option<usize>,
    /// Keyframes and the clusters they are in, by time; empty if the file has
    /// no index.
    index: Vec<(Micros, u64)>,
    /// The subtitles in the index, by time.
    subtitles: Vec<Listed>,
    /// Where the first cluster is.
    first: u64,
    place: Place,
    /// What is left of a block with several packets in it.
    laced: VecDeque<Piece>,
    /// Pictures before this place in the file are left out,
    pictures_from: u64,
    /// and those before a keyframe: something they build on is lost.
    lost: bool,
    /// Other packets that are over before this are left out.
    others_from: Micros,
}

/// How the packets of a track are found and turned into those of a stream.
struct Track {
    /// What blocks call it.
    number: u64,
    stream: usize,
    packing: Packing,
    /// How long a packet is, if they all are the same.
    step: Micros,
    /// Taken from the times in the file: what a decoder gives out before the
    /// sound begins.
    delay: Micros,
}

enum Packing {
    None,
    /// Every packet starts with these bytes, which the file leaves out.
    Stripped(Vec<u8>),
    Zlib,
}

/// Where reading goes on.
#[derive(Debug, Clone, Copy)]
struct Place {
    at: u64,
    /// The cluster this is in, where it ends if that is known, and its time in
    /// ticks.
    cluster: u64,
    end: Option<u64>,
    time: i64,
}

impl Place {
    fn at(cluster: u64) -> Self {
        Self { at: cluster, cluster, end: None, time: 0 }
    }
}

/// A subtitle in the index of the file.
struct Listed {
    pts: Micros,
    /// Not known if it is 0.
    duration: Micros,
    cluster: u64,
    /// Where the block is, counted from the contents of the cluster.
    block: u64,
}

/// One or more packets of a track in the file.
#[derive(Debug, Clone, Copy)]
struct Block {
    at: u64,
    track: usize,
    pts: Micros,
    duration: Micros,
    keyframe: bool,
    /// How its packets are told apart; 0 is a single one.
    lacing: u8,
    data: u64,
    len: u64,
}

struct Piece {
    track: usize,
    pts: Micros,
    duration: Micros,
    keyframe: bool,
    data: u64,
    len: usize,
}

fn codec_of(id: &str) -> Codec {
    match id {
        "V_MPEG4/ISO/AVC" => Codec::H264,
        "V_MPEGH/ISO/HEVC" => Codec::Hevc,
        "V_VP8" => Codec::Vp8,
        "V_VP9" => Codec::Vp9,
        "V_AV1" => Codec::Av1,
        "V_MPEG2" | "V_MPEG1" => Codec::Mpeg2,
        "A_OPUS" => Codec::Opus,
        "A_VORBIS" => Codec::Vorbis,
        "A_FLAC" => Codec::Flac,
        "A_MPEG/L3" => Codec::Mp3,
        "A_MPEG/L2" => Codec::Mp2,
        // Also with a kind behind it, as in "A_AC3/BSID9".
        id if id.starts_with("A_AC3") => Codec::Ac3,
        id if id.starts_with("A_EAC3") => Codec::Eac3,
        "A_TRUEHD" => Codec::TrueHd,
        // DTS Express has no core to decode.
        "A_DTS/EXPRESS" => Codec::Unknown,
        id if id.starts_with("A_DTS") => Codec::Dts,
        id if id.starts_with("A_AAC") => Codec::Aac,
        id if id.starts_with("A_PCM") => Codec::Pcm,
        "S_TEXT/UTF8" | "S_TEXT/ASCII" => Codec::SubRip,
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Codec::Ass,
        "S_TEXT/WEBVTT" => Codec::WebVtt,
        "S_HDMV/PGS" => Codec::Pgs,
        "S_VOBSUB" => Codec::VobSub,
        "S_DVBSUB" => Codec::DvbSub,
        _ => Codec::Unknown,
    }
}

/// What was done to the packets to save space: older versions of mkvmerge cut
/// off the start of AC-3 and DTS, and compressed subtitles.
fn packing(t: &TrackEntry) -> Packing {
    let encodings = t.content_encodings().unwrap_or_default();
    let found = encodings.iter().filter(|e| e.scope() & 1 != 0).find_map(|e| match e.encoding() {
        ContentEncodingValue::Compression(c) => match c.algo() {
            ContentCompAlgo::Stripping => c.settings().filter(|s| !s.is_empty()).map(|s| Packing::Stripped(s.to_vec())),
            ContentCompAlgo::Zlib => Some(Packing::Zlib),
            _ => None,
        },
        _ => None,
    });
    found.unwrap_or(Packing::None)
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

/// What a file says about itself, in the elements around the packets.
struct About {
    /// Nanoseconds per tick, and how many of them the video lasts.
    tick_ns: u64,
    ticks: f64,
    tracks: Vec<u8>,
    chapters: Option<Vec<u8>>,
    cues: Option<Vec<u8>>,
    fonts: Vec<(u64, u64)>,
    /// Where the contents of the segment start; places are counted from there.
    segment: u64,
    first: u64,
}

impl About {
    fn read(file: &mut Window) -> Option<Self> {
        let mut at = file.head(0).filter(|h| h.id == ebml::EBML).and_then(|h| (h.len as u64).checked_add(h.size?))?;
        let segment = loop {
            let h = file.head(at)?;
            at += h.len as u64;
            match h.id {
                ebml::SEGMENT => break at,
                ebml::VOID => at += h.size?,
                _ => return None,
            }
        };
        // Up to the first cluster everything is looked at. What comes behind
        // them, as the index mostly does, is in a list at the start.
        let mut found: Vec<(u32, u64)> = Vec::new();
        let mut listed: Vec<(u32, u64)> = Vec::new();
        at = segment;
        for _ in 0..1000 {
            let Some(h) = file.head(at).filter(|h| h.id != ebml::CLUSTER) else { break };
            if h.id == ebml::SEEK_HEAD {
                let list = file.element(at, h.id).unwrap_or_default();
                for (_, seek) in elements(&list).filter(|e| e.0 == ebml::SEEK) {
                    let get = |id| elements(seek).find(|e| e.0 == id).map(|e| unsigned(e.1));
                    if let (Some(id), Some(p)) = (get(ebml::SEEK_ID), get(ebml::SEEK_POSITION)) {
                        listed.push((id as u32, segment.saturating_add(p)));
                    }
                }
            }
            found.push((h.id, at));
            let Some(size) = h.size else { break };
            at = at.saturating_add(h.len as u64).saturating_add(size);
        }
        found.extend(listed);
        let mut get = |id| found.iter().filter(|f| f.0 == id).find_map(|f| file.element(f.1, id));
        let (info, tracks) = (get(ebml::INFO).unwrap_or_default(), get(ebml::TRACKS)?);
        let (chapters, cues) = (get(ebml::CHAPTERS), get(ebml::CUES));
        // Not listed in every file, and not to be read as a whole.
        let attached = found.iter().find(|f| f.0 == ebml::ATTACHMENTS).map(|f| f.1);
        let fonts = attached.map(|at| fonts(file, at)).unwrap_or_default();
        let get_info = |id| elements(&info).find(|e| e.0 == id).map(|e| e.1);
        let ticks = get_info(ebml::DURATION).map_or(0.0, |b| match b.len() {
            4 => f32::from_bits(unsigned(b) as u32) as f64,
            _ => f64::from_bits(unsigned(b)),
        });
        let tick_ns = get_info(ebml::TIMESTAMP_SCALE).map(unsigned).filter(|n| *n > 0).unwrap_or(1_000_000);
        let first = if is_cluster(file, at) { at } else { find_cluster(file, segment, LOOK).unwrap_or(at) };
        Some(Self { tick_ns, ticks, tracks, chapters, cues, fonts, segment, first })
    }

    /// Has the library read a small file with nothing but the tracks and
    /// chapters. The rest it insists on is the same in all of them.
    fn parse(&self, chapters: bool) -> Result<MatroskaFile<Cursor<Vec<u8>>>, DemuxError> {
        let mut inner = vec![
            element(ebml::INFO, &[element(0x4d80, b"-"), element(0x5741, b"-")].concat()),
            element(ebml::TRACKS, &self.tracks),
        ];
        if let Some(c) = self.chapters.as_ref().filter(|_| chapters) {
            inner.push(element(ebml::CHAPTERS, c));
        }
        inner.push(element(ebml::CLUSTER, &element(ebml::TIMESTAMP, &[0])));
        let format = [
            element(0x4286, &[1]),
            element(0x42f7, &[1]),
            element(0x42f2, &[4]),
            element(0x42f3, &[8]),
            element(0x4282, b"matroska"),
            element(0x4287, &[4]),
            element(0x4285, &[2]),
        ];
        let whole = [element(ebml::EBML, &format.concat()), element(ebml::SEGMENT, &inner.concat())].concat();
        MatroskaFile::open(Cursor::new(whole))
    }

    /// The subtitles in the index that say where exactly they are. Those of
    /// the tracks in `numbers`.
    fn subtitles(&self, numbers: &[u64]) -> Vec<Listed> {
        let mut found = Vec::new();
        for (_, point) in elements(self.cues.as_deref().unwrap_or_default()).filter(|e| e.0 == ebml::CUE_POINT) {
            let Some((_, time)) = elements(point).find(|e| e.0 == ebml::CUE_TIME) else { continue };
            for (_, place) in elements(point).filter(|e| e.0 == ebml::CUE_TRACK_POSITIONS) {
                let get = |id| elements(place).find(|e| e.0 == id).map(|e| unsigned(e.1));
                if get(ebml::CUE_TRACK).is_some_and(|n| numbers.contains(&n))
                    && let (Some(p), Some(block)) = (get(ebml::CUE_CLUSTER_POSITION), get(ebml::CUE_RELATIVE_POSITION))
                {
                    found.push(Listed {
                        pts: micros(unsigned(time) as i64, self.tick_ns),
                        duration: micros(get(ebml::CUE_DURATION).unwrap_or(0) as i64, self.tick_ns),
                        cluster: self.segment.saturating_add(p),
                        block,
                    });
                }
            }
        }
        found.sort_by_key(|l| l.pts);
        found.shrink_to_fit();
        found
    }

    /// The keyframes of the track in the index, and their clusters.
    fn index(&self, track: u64) -> Vec<(Micros, u64)> {
        let mut index = Vec::new();
        for (_, point) in elements(self.cues.as_deref().unwrap_or_default()).filter(|e| e.0 == ebml::CUE_POINT) {
            let Some((_, time)) = elements(point).find(|e| e.0 == ebml::CUE_TIME) else { continue };
            for (_, place) in elements(point).filter(|e| e.0 == ebml::CUE_TRACK_POSITIONS) {
                let get = |id| elements(place).find(|e| e.0 == id).map(|e| unsigned(e.1));
                if let (Some(n), Some(p)) = (get(ebml::CUE_TRACK), get(ebml::CUE_CLUSTER_POSITION))
                    && n == track
                {
                    index.push((micros(unsigned(time) as i64, self.tick_ns), self.segment.saturating_add(p)));
                }
            }
        }
        index.sort_unstable();
        index.dedup_by_key(|i| i.0);
        index.shrink_to_fit();
        index
    }
}

/// The parts of the element at `at`, if it is `id`: where they and their
/// contents begin, and how long those are. Reads nothing but their heads.
fn parts(file: &mut Window, at: u64, id: u32) -> Vec<(u32, u64, u64, u64)> {
    let mut parts = Vec::new();
    let Some(h) = file.head(at).filter(|h| h.id == id) else { return parts };
    let mut at = at + h.len as u64;
    let end = at.saturating_add(h.size.unwrap_or(0));
    while at < end && parts.len() < 1000 {
        let Some((h, size)) = file.head(at).and_then(|h| Some((h, h.size?))) else { break };
        parts.push((h.id, at, at + h.len as u64, size));
        at = at.saturating_add(h.len as u64).saturating_add(size);
    }
    parts
}

/// The fonts among the files that the element at `at` holds.
fn fonts(file: &mut Window, at: u64) -> Vec<(u64, u64)> {
    let mut found = Vec::new();
    for (_, at, ..) in parts(file, at, ebml::ATTACHMENTS) {
        let inside = parts(file, at, ebml::ATTACHED_FILE);
        let mut text = |id| {
            let (_, _, at, len) = *inside.iter().find(|p| p.0 == id)?;
            Some(String::from_utf8_lossy(file.peek(at, len.min(1000) as usize)).to_ascii_lowercase())
        };
        let (name, kind) = (text(ebml::FILE_NAME).unwrap_or_default(), text(ebml::FILE_TYPE).unwrap_or_default());
        let is_font = kind.contains("font") || [".ttf", ".otf", ".ttc", ".otc"].iter().any(|e| name.ends_with(e));
        if let Some(&(_, _, at, len)) = inside.iter().find(|p| p.0 == ebml::FILE_DATA).filter(|_| is_font) {
            found.push((at, len));
        }
    }
    found
}

/// Damaged files say anything; sums of what this gives do not overflow.
fn micros(ticks: i64, tick_ns: u64) -> Micros {
    const MOST: i128 = 1 << 60;
    (ticks as i128 * tick_ns as i128 / 1000).clamp(-MOST, MOST) as Micros
}

/// Whether a cluster starts at `at`. Its id alone may also be found among the
/// bytes of a picture.
fn is_cluster(file: &mut Window, at: u64) -> bool {
    let b = file.peek(at, 2 * Head::MOST);
    let Some(h) = Head::of(b).filter(|h| h.id == ebml::CLUSTER) else { return false };
    const START: [u32; 6] =
        [ebml::TIMESTAMP, ebml::CRC, ebml::VOID, ebml::PREV_SIZE, ebml::POSITION, ebml::SILENT_TRACKS];
    Head::of(&b[h.len..]).is_some_and(|h| START.contains(&h.id))
}

fn find_cluster(file: &mut Window, from: u64, limit: u64) -> Option<u64> {
    file.find(ebml::CLUSTER.to_be_bytes(), from, limit, is_cluster)
}

/// Sizes of the packets in a block that starts with `b`, except the last one,
/// and the bytes that tell them.
fn sizes(b: &[u8], lacing: u8, len: u64) -> Option<(Vec<u64>, usize)> {
    let count = *b.first()? as usize;
    let mut at = 1;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        // As many bytes of 255 as fit, and the rest.
        1 => {
            for _ in 0..count {
                let full = b.get(at..)?.iter().take_while(|b| **b == 255).count();
                sizes.push(full as u64 * 255 + *b.get(at + full)? as u64);
                at += full + 1;
            }
        }
        2 => {
            let each = (len - 1) / (count as u64 + 1);
            sizes.resize(count, each);
        }
        // The first one, then how much larger each is than the one before.
        _ => {
            let mut size = 0i64;
            for i in 0..count {
                let (n, used) = number(b.get(at..)?)?;
                let n = n? as i64;
                size = if i == 0 { n } else { size + n - ((1i64 << (7 * used - 1)) - 1) };
                sizes.push(u64::try_from(size).ok()?);
                at += used;
            }
        }
    }
    (sizes.iter().sum::<u64>() + at as u64 <= len).then_some((sizes, at))
}

impl MkvDemuxer {
    pub fn open(file: Source) -> Result<Self> {
        let mut file = Window::new(file)?;
        let about = About::read(&mut file).ok_or_else(|| Error::Malformed("matroska: no description of the tracks".into()))?;
        let header = about
            .parse(true)
            .or_else(|_| about.parse(false))
            .map_err(|e| Error::Malformed(format!("matroska: {e}")))?;
        // What is not a number or endless is not known.
        let duration = Some(about.ticks * about.tick_ns as f64 / 1000.0).filter(|d| (1.0..1e15).contains(d));

        let mut streams = Vec::new();
        let mut tracks = Vec::new();
        let mut video = None;
        for t in header.tracks() {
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
            if kind == StreamKind::Video && video.is_none() && codec != Codec::Unknown {
                video = Some(index);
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
                interlacing: None,
            });
            mend::colours(streams.last_mut().expect("just added"));
            tracks.push(Track {
                number: t.track_number().get(),
                stream: index,
                packing: packing(t),
                step: t.default_duration().map_or(0, |d| (d.get() / 1000).min(1_000_000) as Micros),
                delay: t.codec_delay().filter(|_| codec == Codec::Opus).map_or(0, |d| (d / 1000) as Micros),
            });
        }
        let number = video.and_then(|v| tracks.iter().find(|t: &&Track| t.stream == v)).map(|t| t.number);

        let texts: Vec<u64> = tracks.iter().filter(|t| streams[t.stream].codec.is_subtitle()).map(|t| t.number).collect();

        let mut demuxer = Self {
            subtitles: about.subtitles(&texts),
            index: number.map(|n| about.index(n)).unwrap_or_default(),
            chapters: chapters(&header),
            fonts: about.fonts,
            first: about.first,
            place: Place::at(about.first),
            file,
            streams,
            tracks,
            tick_ns: about.tick_ns,
            duration: duration.map(|d| d as Micros),
            video,
            laced: VecDeque::new(),
            pictures_from: 0,
            lost: false,
            others_from: Micros::MIN,
        };
        demuxer.find_sets();
        if demuxer.duration.is_none() && !demuxer.file.is_endless() {
            demuxer.measure();
        }
        Ok(demuxer)
    }

    /// Looks for the parameter sets in the first pictures if the header has
    /// none.
    fn find_sets(&mut self) {
        let Some(video) = self.video.filter(|v| mend::lacks_sets(&self.streams[*v])) else { return };
        for _ in 0..256 {
            let Ok(Some(p)) = self.read_packet() else { break };
            if p.stream == video && mend::from_keyframe(&mut self.streams[video], &p.data) {
                break;
            }
        }
        self.go(self.first);
    }

    /// Finds out how long the video is from its last packets: recordings of
    /// browsers, and those that were cut short, do not say.
    fn measure(&mut self) {
        let size = self.file.size(0);
        let spans = [1, 8, 64].map(|n| size.saturating_sub(n << 20).max(self.first));
        let Some(last) = spans.into_iter().find_map(|from| find_cluster(&mut self.file, from, size - from.min(size))) else {
            return;
        };
        self.go(last);
        let mut end = 0;
        while let Some(b) = self.next_block() {
            self.laced.clear();
            self.open_block(&b);
            end = end.max(self.laced.back().map_or(0, |p| p.pts + p.duration));
        }
        self.duration = (end > 0).then_some(end);
        self.go(self.first);
    }

    /// Continues with the cluster at `cluster`.
    fn go(&mut self, cluster: u64) {
        self.place = Place::at(cluster);
        self.laced.clear();
        self.file.error = None;
        (self.pictures_from, self.lost, self.others_from) = (0, false, Micros::MIN);
    }

    /// The next block of a known track. Goes on behind what is damaged.
    fn next_block(&mut self) -> Option<Block> {
        loop {
            let at = self.place.at;
            let head = self.file.head(at);
            let Some((h, data, end)) = head.and_then(|h| {
                let data = at + h.len as u64;
                let end = match h.size {
                    Some(size) => data.checked_add(size)?,
                    // Then what is in it follows as if it were not inside.
                    None if h.id == ebml::CLUSTER => data,
                    None => return None,
                };
                // Only a cluster may be cut off: what is there of it plays.
                let limit = if at < self.place.end.unwrap_or(0) { self.place.end } else { None };
                let fits = h.id == ebml::CLUSTER || end <= limit.unwrap_or(u64::MAX).min(self.file.size(end));
                fits.then_some((h, data, end))
            }) else {
                self.skip_damage()?;
                continue;
            };
            self.place.at = end;
            match h.id {
                ebml::CLUSTER => {
                    self.place = Place { at: data, cluster: at, end: h.size.map(|_| end), time: self.place.time }
                }
                ebml::TIMESTAMP => self.place.time = unsigned(self.file.peek(data, (end - data).min(8) as usize)) as i64,
                ebml::SIMPLE_BLOCK | ebml::BLOCK_GROUP if end - data <= LARGEST => {
                    let block = if h.id == ebml::SIMPLE_BLOCK {
                        self.block(at, data, end, None)
                    } else {
                        self.group(at, data, end)
                    };
                    if let Some(b) = block {
                        return Some(b);
                    }
                }
                ebml::SEEK_HEAD | ebml::INFO | ebml::TRACKS | ebml::CHAPTERS | ebml::TAGS | ebml::ATTACHMENTS => {}
                ebml::CUES | ebml::POSITION | ebml::PREV_SIZE | ebml::SILENT_TRACKS | ebml::ENCRYPTED_BLOCK => {}
                ebml::VOID | ebml::CRC => {}
                // Another file behind this one, which knows nothing of these
                // tracks.
                ebml::EBML | ebml::SEGMENT => {
                    self.place.at = at;
                    return None;
                }
                _ => {
                    self.place.at = at;
                    self.skip_damage()?;
                }
            }
        }
    }

    /// Goes to the next cluster that can be read, if there is one.
    fn skip_damage(&mut self) -> Option<()> {
        const NEAR: u64 = 4 << 20;
        let from = self.place.at.max(self.place.cluster) + 1;
        if from >= self.file.size(from) {
            return None;
        }
        let end = self.place.end.filter(|e| *e >= from && is_cluster(&mut self.file, *e));
        let next = end
            .or_else(|| find_cluster(&mut self.file, from, NEAR))
            .or_else(|| {
                // The index knows of one without looking everywhere.
                let known = self.index.iter().map(|i| i.1).find(|c| *c >= from + NEAR)?;
                is_cluster(&mut self.file, known).then_some(known)
            })
            .or_else(|| find_cluster(&mut self.file, from + NEAR, LOOK))?;
        log::warn!("matroska: {} damaged bytes left out", next - self.place.at);
        self.place = Place { time: self.place.time, ..Place::at(next) };
        self.lost = true;
        Some(())
    }

    /// The block whose contents are from `data` to `end`; `duration` is known
    /// for one in a group, which then also says if it is a keyframe.
    fn block(&mut self, at: u64, data: u64, end: u64, group: Option<(Micros, bool)>) -> Option<Block> {
        let b = self.file.peek(data, Head::MOST);
        let (n, used) = number(b)?;
        let (time, flags) = (i16::from_be_bytes([*b.get(used)?, *b.get(used + 1)?]), *b.get(used + 2)?);
        let track = self.tracks.iter().position(|t| Some(t.number) == n)?;
        let (duration, keyframe) = group.unwrap_or((0, flags & 0x80 != 0));
        let data = data + used as u64 + 3;
        Some(Block {
            at,
            track,
            pts: micros(self.place.time.saturating_add(time as i64), self.tick_ns) - self.tracks[track].delay,
            duration,
            // Everything but pictures can be decoded by itself.
            keyframe: keyframe || Some(self.tracks[track].stream) != self.video,
            lacing: flags >> 1 & 3,
            data,
            len: end.checked_sub(data)?,
        })
    }

    fn group(&mut self, at: u64, data: u64, end: u64) -> Option<Block> {
        let (mut block, mut duration, mut keyframe) = (None, 0, true);
        let mut p = data;
        while p < end {
            let h = self.file.head(p)?;
            let inside = p + h.len as u64;
            let next = inside.checked_add(h.size?).filter(|n| *n <= end)?;
            match h.id {
                ebml::BLOCK => block = Some((inside, next)),
                ebml::BLOCK_DURATION => {
                    duration = unsigned(self.file.peek(inside, (next - inside).min(8) as usize)) as i64;
                }
                ebml::REFERENCE_BLOCK => keyframe = false,
                _ => {}
            }
            p = next;
        }
        let (data, end) = block?;
        self.block(at, data, end, Some((micros(duration, self.tick_ns), keyframe)))
    }

    /// Notes the packets of a block.
    fn open_block(&mut self, b: &Block) {
        let piece = |i: u64, step: Micros, data: u64, len: u64| Piece {
            track: b.track,
            pts: b.pts + i as Micros * step,
            duration: step,
            keyframe: b.keyframe,
            data,
            len: len as usize,
        };
        let usual = self.tracks[b.track].step;
        if b.lacing == 0 {
            return self.laced.push_back(piece(0, if b.duration > 0 { b.duration } else { usual }, b.data, b.len));
        }
        // There are at most 256 packets, small ones.
        let Some((sizes, used)) = sizes(self.file.peek(b.data, 8 << 10), b.lacing, b.len) else { return };
        let count = sizes.len() as u64 + 1;
        let step = if usual > 0 { usual } else { b.duration.clamp(0, 1 << 40) / count as Micros };
        let mut at = b.data + used as u64;
        for (i, size) in sizes.iter().enumerate() {
            self.laced.push_back(piece(i as u64, step, at, *size));
            at += size;
        }
        self.laced.push_back(piece(count - 1, step, at, b.data + b.len - at));
    }

    /// Reads what a piece stands for; `None` if that cannot be done.
    fn load(&mut self, p: Piece) -> Option<Packet> {
        let track = &self.tracks[p.track];
        let mut data = match &track.packing {
            Packing::Stripped(start) => {
                let mut d = Vec::with_capacity(start.len() + p.len);
                d.extend(start);
                d
            }
            _ => Vec::new(),
        };
        if let Err(e) = self.file.read(p.data, p.len, &mut data) {
            self.file.error = Some(e);
            return None;
        }
        if matches!(track.packing, Packing::Zlib) {
            data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, 16 << 20).ok()?;
        }
        Some(Packet { stream: track.stream, pts: p.pts, dts: p.pts, duration: p.duration, keyframe: p.keyframe, data })
    }

    fn is_video(&self, b: &Block) -> bool {
        Some(self.tracks[b.track].stream) == self.video
    }

    /// A cluster that starts not after `to`, close before it.
    fn cluster_before(&mut self, to: Micros) -> u64 {
        // What is behind the end of a file that was cut off is of no use.
        let known = self.index[..self.index.partition_point(|i| i.0 <= to)].iter().rev().take(1000);
        if let Some(&(_, c)) = known.into_iter().find(|i| is_cluster(&mut self.file, i.1)) {
            return c;
        }
        // Without an index, halves of the file are left out until little is
        // left to look through.
        const LITTLE: u64 = 4 << 20;
        let (mut from, mut end) = (self.first, self.file.size(0));
        while end.saturating_sub(from) > LITTLE {
            let middle = from + (end - from) / 2;
            match find_cluster(&mut self.file, middle, end - middle) {
                Some(c) if self.time_of(c).is_some_and(|t| t <= to) => from = c,
                _ => end = middle,
            }
        }
        from
    }

    /// Subtitles that come before `end` in the file and are still on at `to`.
    fn subtitles_before(&mut self, end: u64, to: Micros) -> VecDeque<Piece> {
        let mut found = VecDeque::new();
        if !self.tracks.iter().any(|t| self.streams[t.stream].codec.is_subtitle()) {
            return found;
        }
        if self.subtitles.is_empty() {
            let (time, bytes) = SUBTITLES_BACK;
            let mut from = self.cluster_before(to - time);
            if end.saturating_sub(from) > bytes {
                from = find_cluster(&mut self.file, end - bytes, bytes).unwrap_or(end);
            }
            self.go(from);
            while self.place.at < end
                && let Some(b) = self.next_block()
            {
                self.keep_subtitle(&b, end, to, &mut found);
            }
            return found;
        }
        // Signs that are on for a whole scene are rare, and longer ones are not
        // worth looking through the whole list.
        let last = self.subtitles.partition_point(|l| l.pts <= to);
        for i in last.saturating_sub(500)..last {
            let l = &self.subtitles[i];
            let length = if l.duration > 0 { l.duration } else { SUBTITLES_BACK.0 };
            if l.pts + length <= to || l.cluster >= end {
                continue;
            }
            let (cluster, block) = (l.cluster, l.block);
            let (Some(head), Some(time)) = (self.file.head(cluster), self.ticks_of(cluster)) else { continue };
            self.place = Place { time, at: (cluster + head.len as u64).saturating_add(block), ..Place::at(cluster) };
            if let Some(b) = self.next_block() {
                self.keep_subtitle(&b, end, to, &mut found);
            }
        }
        found
    }

    fn keep_subtitle(&mut self, b: &Block, end: u64, to: Micros, found: &mut VecDeque<Piece>) {
        let codec = self.streams[self.tracks[b.track].stream].codec;
        let length = match b.duration {
            // Until the next; whoever draws them finds the last.
            0 if codec.is_pictures() => SUBTITLES_BACK.0,
            0 => SUBTITLE,
            d => d,
        };
        let on = b.pts <= to && b.pts + length > to;
        if on && b.at < end && codec.is_subtitle() {
            self.laced.clear();
            self.open_block(b);
            found.append(&mut self.laced);
        }
    }

    fn time_of(&mut self, cluster: u64) -> Option<Micros> {
        self.ticks_of(cluster).map(|t| micros(t, self.tick_ns))
    }

    fn ticks_of(&mut self, cluster: u64) -> Option<i64> {
        let mut at = cluster + self.file.head(cluster)?.len as u64;
        for _ in 0..8 {
            let h = self.file.head(at)?;
            let (data, size) = (at + h.len as u64, h.size?);
            if h.id == ebml::TIMESTAMP {
                return Some(unsigned(self.file.peek(data, size.min(8) as usize)) as i64);
            }
            at = data.checked_add(size)?;
        }
        None
    }

    /// The last keyframe at or before `to` from the cluster on: its place, its
    /// cluster and its time. Only the heads of the packets are read. One at
    /// `enough` or later is known to be the last.
    fn keyframe(&mut self, cluster: u64, to: Micros, enough: Micros) -> Option<(u64, u64, Micros)> {
        self.go(cluster);
        let mut found = None;
        while let Some(b) = self.next_block() {
            if !self.is_video(&b) {
                continue;
            }
            if b.pts > to {
                // The very first picture of a video may come a little late.
                if found.is_none() && cluster == self.first && b.keyframe {
                    found = Some((b.at, self.place.cluster, b.pts));
                }
                break;
            }
            if b.keyframe {
                found = Some((b.at, self.place.cluster, b.pts));
                if b.pts >= enough {
                    break;
                }
            }
        }
        found
    }
}

fn chapters<R: std::io::Read + std::io::Seek>(file: &MatroskaFile<R>) -> Vec<Chapter> {
    // Editions are alternative chapter lists; the first is the main one.
    let atoms = file.chapters().and_then(|e| e.first()).map_or(&[][..], |e| e.chapter_atoms());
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

impl Demuxer for MkvDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn duration(&self) -> Option<Micros> {
        self.duration
    }

    fn chapters(&self) -> Vec<Chapter> {
        self.chapters.clone()
    }

    fn fonts(&self) -> Vec<(u64, u64)> {
        self.fonts.clone()
    }

    fn keyframes(&self) -> Vec<Micros> {
        self.index.iter().map(|i| i.0).collect()
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            while let Some(piece) = self.laced.pop_front() {
                if let Some(p) = self.load(piece) {
                    return Ok(Some(p));
                }
            }
            let Some(b) = self.next_block() else {
                // The end, unless something keeps the rest from being read.
                return self.file.error.take().map_or(Ok(None), |e| Err(e.into()));
            };
            if !self.is_video(&b) {
                if b.pts + b.duration < self.others_from {
                    continue;
                }
            } else if b.at < self.pictures_from || (self.lost && !b.keyframe) {
                continue;
            } else {
                self.lost = false;
            }
            self.open_block(&b);
        }
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        let to = to.max(0);
        if self.video.is_none() {
            let cluster = self.cluster_before(to);
            self.go(cluster);
            self.others_from = to;
            return Ok(to);
        }
        let mut back = 0;
        loop {
            let cluster = self.cluster_before(to - back);
            let listed = self.index[..self.index.partition_point(|i| i.0 <= to)].last().map_or(Micros::MAX, |i| i.0);
            if let Some((at, cluster, pts)) = self.keyframe(cluster, to, listed) {
                let subtitles = self.subtitles_before(cluster, to);
                self.go(cluster);
                self.laced = subtitles;
                (self.pictures_from, self.others_from) = (at, pts - BEFORE);
                return Ok(pts);
            }
            if cluster == self.first || back > to {
                self.go(self.first);
                return Ok(0);
            }
            back = if back == 0 { 2_000_000 } else { back * 2 };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: u32 = 0x4282;

    /// A file with the tracks in `tracks` and what is given behind them.
    fn file(tracks: &[Vec<u8>], rest: &[Vec<u8>]) -> Vec<u8> {
        let info = element(ebml::INFO, &element(ebml::TIMESTAMP_SCALE, &1_000_000u32.to_be_bytes()));
        let inner = [info, element(ebml::TRACKS, &tracks.concat()), rest.concat()].concat();
        [element(ebml::EBML, &element(DOC, b"matroska")), element(ebml::SEGMENT, &inner)].concat()
    }

    /// `kind` is 1 for video, 2 for audio and 17 for subtitles.
    fn track(number: u8, kind: u8, codec: &str, more: &[Vec<u8>]) -> Vec<u8> {
        let video = element(0xe0, &[element(0xb0, &[64]), element(0xba, &[36])].concat());
        let fixed = [element(0xd7, &[number]), element(0x73c5, &[number]), element(0x83, &[kind])].concat();
        let codec = element(0x86, codec.as_bytes());
        element(0xae, &[fixed, codec, if kind == 1 { video } else { Vec::new() }, more.concat()].concat())
    }

    fn cluster(time: u16, blocks: &[Vec<u8>]) -> Vec<u8> {
        element(ebml::CLUSTER, &[element(ebml::TIMESTAMP, &time.to_be_bytes()), blocks.concat()].concat())
    }

    fn simple(track: u8, time: i16, flags: u8, data: &[u8]) -> Vec<u8> {
        element(ebml::SIMPLE_BLOCK, &[&[0x80 | track][..], &time.to_be_bytes(), &[flags], data].concat())
    }

    fn open(name: &str, bytes: &[u8]) -> Result<MkvDemuxer> {
        let path = std::env::temp_dir().join(format!("velo-mkv-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let opened = MkvDemuxer::open(std::fs::File::open(&path).unwrap().into());
        std::fs::remove_file(&path).unwrap();
        opened
    }

    fn packets(d: &mut MkvDemuxer) -> Vec<(usize, Micros, Vec<u8>)> {
        std::iter::from_fn(|| d.read_packet().unwrap()).map(|p| (p.stream, p.pts, p.data)).collect()
    }

    #[test]
    fn several_packets_in_a_block_are_told_apart() {
        let long = vec![7u8; 300];
        // Two sizes, then the packets: 300, 2 and the rest.
        let xiph = [&[2, 255, 45, 2][..], &long, &[1, 2], &[3]].concat();
        let fixed = [2, 1, 1, 2, 2, 3, 3];
        // 300, then 298 less.
        let less = (8191 - 298u16) | 0x4000;
        let own = [&[2, 0x41, 0x2c][..], &less.to_be_bytes(), &long, &[1, 2], &[3]].concat();
        let blocks = [simple(1, 0, 0x02, &xiph), simple(1, 100, 0x04, &fixed), simple(1, 200, 0x06, &own)];
        let each = element(0x23_e383, &20_000_000u32.to_be_bytes());
        let mut d = open("laced", &file(&[track(1, 2, "A_MPEG/L3", &[each])], &[cluster(1000, &blocks)])).unwrap();
        let ms = |n: Micros| n * 1000;
        let want = [
            (0, ms(1000), long.clone()),
            (0, ms(1020), vec![1, 2]),
            (0, ms(1040), vec![3]),
            (0, ms(1100), vec![1, 1]),
            (0, ms(1120), vec![2, 2]),
            (0, ms(1140), vec![3, 3]),
            (0, ms(1200), long),
            (0, ms(1220), vec![1, 2]),
            (0, ms(1240), vec![3]),
        ];
        assert_eq!(packets(&mut d), want);
        assert_eq!(d.duration(), Some(ms(1260)), "measured, as the file does not say");
    }

    #[test]
    fn compressed_subtitles_are_unpacked() {
        let text = "Salom, dunyo";
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 6);
        let compression = element(0x5034, &element(0x4254, &[0]));
        let encodings = element(0x6d80, &element(0x6240, &[element(0x5033, &[0]), compression].concat()));
        let block = element(ebml::BLOCK, &[&[0x81, 0, 5, 0][..], &packed].concat());
        let group = element(ebml::BLOCK_GROUP, &[block, element(ebml::BLOCK_DURATION, &[7, 208])].concat());
        let tracks = [track(1, 17, "S_TEXT/UTF8", &[encodings])];
        let mut d = open("zlib", &file(&tracks, &[cluster(0, &[group])])).unwrap();
        let p = d.read_packet().unwrap().unwrap();
        assert_eq!((p.pts, p.duration, String::from_utf8(p.data).unwrap().as_str()), (5000, 2_000_000, text));
    }

    /// As browsers record: nothing says how long clusters are or the whole is.
    #[test]
    fn a_live_recording_can_be_seeked() {
        let mut open_end = Vec::new();
        for c in 0..20u16 {
            open_end.extend(ebml::CLUSTER.to_be_bytes());
            open_end.push(0xff);
            open_end.extend(element(ebml::TIMESTAMP, &(c * 1000).to_be_bytes()));
            for i in 0..4 {
                open_end.extend(simple(1, i * 250, if i == 0 { 0x80 } else { 0 }, &[c as u8, i as u8]));
            }
        }
        let mut d = open("live", &file(&[track(1, 1, "V_VP8", &[])], &[open_end])).unwrap();
        assert_eq!(d.duration(), Some(19_750_000));
        assert_eq!(packets(&mut d).len(), 80);
        for to in [0, 300_000, 999_999, 1_000_000, 12_345_678, 19_750_000, 99_000_000] {
            let key = (to / 1_000_000).min(19);
            assert_eq!(d.seek(to).unwrap(), key * 1_000_000, "{to}");
            assert_eq!(d.read_packet().unwrap().unwrap().data, [key as u8, 0]);
        }
    }

    /// Whatever is wrong with a file, it is read to some end.
    #[test]
    fn attached_fonts_are_found_where_they_are() {
        let attached = |name: &[u8], kind: &[u8], data: &[u8]| {
            let (name, kind) = (element(ebml::FILE_NAME, name), element(ebml::FILE_TYPE, kind));
            let parts = [name, kind, element(ebml::FILE_DATA, data)];
            element(ebml::ATTACHED_FILE, &parts.concat())
        };
        let files = [
            attached(b"cover.jpg", b"image/jpeg", b"picture"),
            attached(b"A.TTF", b"application/octet-stream", b"first font"),
            attached(b"b", b"application/x-truetype-font", b"second"),
        ];
        let rest = [element(ebml::ATTACHMENTS, &files.concat()), cluster(0, &[simple(1, 0, 0x80, &[1])])];
        let bytes = file(&[track(1, 1, "V_VP9", &[])], &rest);
        let d = open("fonts", &bytes).unwrap();
        let found: Vec<&[u8]> = d.fonts().iter().map(|&(at, len)| &bytes[at as usize..][..len as usize]).collect();
        assert_eq!(found, [&b"first font"[..], b"second"]);
    }

    #[test]
    fn damaged_bytes_do_no_harm() {
        let blocks = |c: u8| (0..4).map(|i| simple(1, i * 10, if i == 0 { 0x80 } else { 0x06 }, &[1, 0x81, c, 3])).collect::<Vec<_>>();
        let clusters: Vec<_> = (0..6).map(|c| cluster(c * 40, &blocks(c as u8))).collect();
        let good = file(&[track(1, 1, "V_VP8", &[]), track(2, 2, "A_VORBIS", &[])], &clusters);
        let mut seed = 1u32;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as usize
        };
        let mut opened = 0;
        for _ in 0..2000 {
            let mut bad = good.clone();
            for _ in 0..1 + random() % 4 {
                let at = random() % bad.len();
                bad[at] = random() as u8;
            }
            bad.truncate(bad.len() - random() % 3 * (random() % 200));
            let Ok(mut d) = open("damaged", &bad) else { continue };
            opened += 1;
            for to in [None, Some(100_000), Some(Micros::MAX)] {
                if let Some(to) = to {
                    d.seek(to).unwrap();
                }
                assert!(std::iter::from_fn(|| d.read_packet().unwrap()).take(1000).count() < 1000);
            }
        }
        assert!(opened > 1000, "{opened}");
    }
}
