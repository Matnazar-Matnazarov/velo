//! Shared types for velo: streams, packets, frames and the decoder contract.
//!
//! All timestamps are microseconds (`i64`) from the start of the media, so
//! nothing downstream has to know about container time bases.

mod color;
mod playhead;

use std::fmt;

pub use color::{Codes, Color, ColorSpace, Cube, Transfer};
pub use playhead::Playhead;

/// Microseconds.
pub type Micros = i64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    /// MPEG-2 video, and MPEG-1, which the same decoder reads.
    Mpeg2,
    Aac,
    Opus,
    Vorbis,
    Flac,
    /// MPEG audio layer 2, the sound of older broadcasts.
    Mp2,
    Mp3,
    /// Dolby Digital and Dolby Digital Plus.
    Ac3,
    Eac3,
    Dts,
    /// Dolby TrueHD.
    TrueHd,
    Pcm,
    /// Text subtitles.
    SubRip,
    Ass,
    WebVtt,
    /// Timed text in MP4 (tx3g).
    MovText,
    /// Subtitles that are pictures: of Blu-rays, of DVDs and of European
    /// television.
    Pgs,
    VobSub,
    DvbSub,
    Unknown,
}

impl Codec {
    /// Subtitles this player can show.
    pub fn is_subtitle(self) -> bool {
        matches!(self, Self::SubRip | Self::Ass | Self::WebVtt | Self::MovText) || self.is_pictures()
    }

    /// Subtitles that are pictures. One is on until the next comes, which may
    /// be empty.
    pub fn is_pictures(self) -> bool {
        matches!(self, Self::Pgs | Self::VobSub | Self::DvbSub)
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ac3 => f.write_str("AC-3"),
            Self::Eac3 => f.write_str("E-AC-3"),
            Self::Mpeg2 => f.write_str("MPEG-2"),
            Self::TrueHd => f.write_str("TrueHD"),
            other => fmt::Debug::fmt(other, f),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

/// How the codec-private data of a stream is packaged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extradata {
    None,
    /// `avcC` record (H.264; packets hold length-prefixed NAL units).
    Avcc(Vec<u8>),
    /// `hvcC` record (HEVC; packets hold length-prefixed NAL units).
    Hvcc(Vec<u8>),
    /// `av1C` record.
    Av1c(Vec<u8>),
    /// MPEG-4 AudioSpecificConfig (AAC).
    AudioSpecificConfig(Vec<u8>),
    /// How samples that are not compressed are written.
    Pcm(PcmFormat),
    /// Anything else, passed to the decoder as-is.
    Raw(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub bits: u16,
    pub big_endian: bool,
    pub float: bool,
    /// Whether silence is 0 and not half of the range.
    pub signed: bool,
}

#[derive(Debug, Clone)]
pub struct StreamInfo {
    /// Position in the demuxer's stream list; also the value of [`Packet::stream`].
    pub index: usize,
    pub kind: StreamKind,
    pub codec: Codec,
    pub extradata: Extradata,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub language: Option<String>,
    /// Name given to the track by whoever made the file.
    pub title: Option<String>,
    pub default: bool,
    /// Degrees to turn the picture clockwise for display: 0, 90, 180 or 270.
    pub rotation: u16,
    /// Displayed width of a pixel divided by its height (1.0 = square).
    pub pixel_aspect: f32,
    /// What the file says about its colours.
    pub codes: Codes,
    /// Set for H.264 that may have interlaced pictures among others.
    pub interlacing: Option<Interlacing>,
}

/// What is needed to tell interlaced H.264 pictures from others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interlacing {
    /// Frames may be coded as fields in some places only.
    pub mixed: bool,
    /// How many bits the number of a picture has.
    pub number_bits: u8,
    /// Every colour is coded by itself.
    pub separate: bool,
}

impl StreamInfo {
    /// What the numbers of its pictures stand for.
    pub fn color(&self) -> Color {
        // VP8 knows only one kind, whatever the size.
        let usual = Codes { matrix: if self.codec == Codec::Vp8 { 6 } else { 2 }, ..Codes::default() };
        self.codes.or(usual).resolve(self.height)
    }

    /// Picture size as it should look: pixel shape and rotation applied.
    pub fn display_size(&self) -> (f64, f64) {
        let (w, h) = (self.width as f64 * self.pixel_aspect as f64, self.height as f64);
        if self.rotation % 180 == 90 { (h, w) } else { (w, h) }
    }
}

/// A named point in the media.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub start: Micros,
    pub title: String,
}

/// Pixel shape from the coded size and the intended display size. Tiny
/// deviations are rounding in the file, not a real difference.
pub fn pixel_aspect(coded: (u32, u32), display: (f64, f64)) -> f32 {
    let (w, h) = (coded.0 as f64, coded.1 as f64);
    if w <= 0.0 || h <= 0.0 || display.0 <= 0.0 || display.1 <= 0.0 {
        return 1.0;
    }
    let a = (display.0 / display.1) / (w / h);
    if (a - 1.0).abs() < 0.01 || !(0.2..=5.0).contains(&a) { 1.0 } else { a as f32 }
}

#[derive(Debug, Clone)]
pub struct Packet {
    pub stream: usize,
    pub pts: Micros,
    pub dts: Micros,
    pub duration: Micros,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// 8-bit planar 4:2:0.
    I420,
    /// 10-bit planar 4:2:0, little-endian 16-bit samples (low 10 bits used).
    I420P10,
    /// 8-bit 4:2:0, Y plane then one interleaved UV plane (GPU decoders).
    Nv12,
    /// 10-bit 4:2:0 like NV12, 16-bit samples with the value in the high bits.
    P010,
}

impl PixelFormat {
    /// Two planes (Y, interleaved UV) rather than three.
    pub fn semi_planar(self) -> bool {
        matches!(self, Self::Nv12 | Self::P010)
    }

    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::I420 | Self::Nv12 => 1,
            Self::I420P10 | Self::P010 => 2,
        }
    }
}

/// Set when the renderer can show pictures straight from GPU memory
/// (DMA-BUF import). Decoders then hand out [`DmaBuf`] frames instead of
/// copying pixels to the CPU. Cleared again if an import ever fails.
pub static ZERO_COPY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a DMA-BUF is known by. Other systems have none, so there no
/// [`DmaBufPlane`] can ever be made.
#[cfg(unix)]
pub type DmaBufFd = std::os::fd::OwnedFd;
#[cfg(not(unix))]
pub type DmaBufFd = std::convert::Infallible;

/// One plane of a picture in GPU memory, shared as a Linux DMA-BUF.
#[derive(Debug)]
pub struct DmaBufPlane {
    pub fd: DmaBufFd,
    pub offset: u64,
    pub pitch: u64,
    /// DRM format modifier (memory tiling).
    pub modifier: u64,
}

/// A picture that stays in GPU memory: Y plane, then the interleaved UV plane.
#[derive(Debug)]
pub struct DmaBuf {
    pub planes: Vec<DmaBufPlane>,
    /// While this lives, the decoder does not draw into the memory again.
    pub lease: Option<std::sync::Arc<()>>,
}

/// A decoded picture, in CPU memory or (with `gpu`) in GPU memory.
#[derive(Clone)]
pub struct VideoFrame {
    pub pts: Micros,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: Color,
    /// Y, U, V planes (Y, UV and an empty third plane when semi-planar).
    pub planes: [Vec<u8>; 3],
    /// Bytes per row of each plane.
    pub strides: [usize; 3],
    /// Its even and odd lines may show different moments.
    pub interlaced: bool,
    /// Set for zero-copy frames; `planes` are then empty.
    pub gpu: Option<std::sync::Arc<DmaBuf>>,
}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame")
            .field("pts", &self.pts)
            .field("size", &(self.width, self.height))
            .field("format", &self.format)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("malformed data: {0}")]
    Malformed(String),
    #[error("decoder: {0}")]
    Decode(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Reads packets out of a container.
pub trait Demuxer: Send {
    fn streams(&self) -> &[StreamInfo];
    /// Total duration, if the container knows it.
    fn duration(&self) -> Option<Micros>;
    /// Next packet in file order, `None` at the end.
    fn read_packet(&mut self) -> Result<Option<Packet>>;
    /// Moves to the last keyframe at or before `to` (of the video stream if
    /// there is one). Returns the position actually reached.
    fn seek(&mut self, to: Micros) -> Result<Micros>;
    /// Presentation times of the video keyframes, ascending, when the
    /// container indexes them (empty when unknown).
    fn keyframes(&self) -> Vec<Micros> {
        Vec::new()
    }
    /// Where in the file the fonts are that its subtitles were made with, and
    /// how long they are.
    fn fonts(&self) -> Vec<(u64, u64)> {
        Vec::new()
    }
    /// Chapters in time order (empty when the container has none).
    fn chapters(&self) -> Vec<Chapter> {
        Vec::new()
    }
}

/// Turns compressed video packets into frames, in presentation order.
///
/// Not `Send`: GPU decoders hold thread-bound driver handles, so a decoder is
/// created on the thread that uses it.
pub trait VideoDecoder {
    fn name(&self) -> &'static str;
    /// Feeds one packet (one access unit).
    fn send(&mut self, packet: &Packet) -> Result<()>;
    /// Returns the next frame ready for display, if any.
    fn receive(&mut self) -> Option<VideoFrame>;
    /// Signals end of stream: buffered frames become available to `receive`.
    fn drain(&mut self);
    /// Drops all state (after a seek). The next packet must be a keyframe.
    fn reset(&mut self);
    /// Hands a frame's buffers back for reuse. Optional.
    fn recycle(&mut self, _frame: VideoFrame) {}

    /// Whether `packet` holds only pictures nothing else refers to, so it
    /// can be skipped when its picture would not be shown anyway (seeking).
    fn disposable(&self, _packet: &Packet) -> bool {
        false
    }

    /// Pictures before `t` will not be used, so the decoder need not hand
    /// them out. Optional; stays in force over [`VideoDecoder::reset`].
    fn skip_before(&mut self, _t: Micros) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_shape() {
        // PAL DVD shown at 16:9.
        assert!((pixel_aspect((720, 576), (1024.0, 576.0)) - 1.4222).abs() < 1e-3);
        assert_eq!(pixel_aspect((1920, 1080), (1920.0, 1080.0)), 1.0);
        assert_eq!(pixel_aspect((1920, 1088), (1920.0, 1080.0)), 1.0);
        assert_eq!(pixel_aspect((0, 0), (1.0, 1.0)), 1.0);
        assert_eq!(pixel_aspect((100, 100), (90_000.0, 1.0)), 1.0);
    }
}
