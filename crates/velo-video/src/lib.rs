//! Video decoders. `open` picks the best one available for a stream.

#[cfg(target_os = "linux")]
mod av1;
#[cfg(windows)]
mod mediafoundation;
pub mod nal;
mod reorder;
mod scan;
pub mod sw;
#[cfg(target_os = "linux")]
pub mod vaapi;
#[cfg_attr(windows, allow(dead_code))]
mod vp9;

use velo_core::{Codec, Error, Result, StreamInfo, VideoDecoder};

/// Where decoding happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// GPU when it supports the stream, otherwise CPU.
    #[default]
    Auto,
    Gpu,
    Cpu,
}

/// Whether the decoder called `name` works on the graphics card.
pub fn on_gpu(name: &str) -> bool {
    name.ends_with("/vaapi") || name.ends_with("/d3d11")
}

/// Opens the best decoder for `stream`: the GPU when allowed and able,
/// otherwise the CPU. Must be called on the thread that will decode.
pub fn open(stream: &StreamInfo, mode: Mode) -> Result<Box<dyn VideoDecoder>> {
    Ok(scan::mark(best(stream, mode)?, stream))
}

fn best(stream: &StreamInfo, mode: Mode) -> Result<Box<dyn VideoDecoder>> {
    if mode != Mode::Cpu {
        match gpu(stream, false) {
            Ok(d) => return Ok(d),
            Err(e) if mode == Mode::Gpu => return Err(e),
            Err(e) => log::info!("GPU decoding unavailable ({e}), using the CPU"),
        }
    }
    cpu(stream)
}

/// Like [`open`], for pictures the program looks at itself (thumbnails): they
/// always come in CPU memory, also while [`velo_core::ZERO_COPY`] is set.
pub fn open_readable(stream: &StreamInfo, mode: Mode) -> Result<Box<dyn VideoDecoder>> {
    if mode != Mode::Cpu {
        match gpu(stream, true) {
            Ok(d) => return Ok(d),
            Err(e) if mode == Mode::Gpu => return Err(e),
            Err(e) => log::debug!("GPU decoding unavailable ({e}), using the CPU"),
        }
    }
    cpu(stream)
}

/// The system's own decoder. `readable` pictures come in CPU memory.
#[cfg(target_os = "linux")]
fn gpu(stream: &StreamInfo, readable: bool) -> Result<Box<dyn VideoDecoder>> {
    let d = vaapi::Vaapi::new(stream)?;
    Ok(Box::new(if readable { d.readable() } else { d }))
}

/// The system's own decoder, whose pictures always come in CPU memory.
#[cfg(windows)]
fn gpu(stream: &StreamInfo, _readable: bool) -> Result<Box<dyn VideoDecoder>> {
    Ok(Box::new(mediafoundation::MediaFoundation::new(stream)?))
}

fn cpu(stream: &StreamInfo) -> Result<Box<dyn VideoDecoder>> {
    match stream.codec {
        Codec::H264 => Ok(Box::new(sw::h264::H264Cpu::new(stream)?)),
        Codec::Av1 => Ok(Box::new(sw::av1::Av1Cpu::new(stream)?)),
        Codec::Mpeg2 => Ok(Box::new(sw::mpeg2::Mpeg2Cpu::new(stream)?)),
        // Windows sells or gives these away as extensions.
        c @ (Codec::Hevc | Codec::Vp9 | Codec::Vp8) if cfg!(windows) => {
            let name = if c == Codec::Hevc { "HEVC" } else { "VP9" };
            Err(Error::Unsupported(format!("{c}: install \"{name} Video Extensions\" from the Microsoft Store")))
        }
        c => Err(Error::Unsupported(format!("no CPU decoder for {c} yet"))),
    }
}
