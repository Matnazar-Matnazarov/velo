//! Video decoders. `open` picks the best one available for a stream.

pub mod nal;
mod reorder;
pub mod sw;
pub mod vaapi;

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

/// Opens the best decoder for `stream`: the GPU when allowed and able,
/// otherwise the CPU. Must be called on the thread that will decode.
pub fn open(stream: &StreamInfo, mode: Mode) -> Result<Box<dyn VideoDecoder>> {
    if mode != Mode::Cpu {
        match vaapi::Vaapi::new(stream) {
            Ok(d) => return Ok(Box::new(d)),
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
        match vaapi::Vaapi::new(stream) {
            Ok(d) => return Ok(Box::new(d.readable())),
            Err(e) if mode == Mode::Gpu => return Err(e),
            Err(e) => log::debug!("GPU decoding unavailable ({e}), using the CPU"),
        }
    }
    cpu(stream)
}

fn cpu(stream: &StreamInfo) -> Result<Box<dyn VideoDecoder>> {
    match stream.codec {
        Codec::H264 => Ok(Box::new(sw::h264::H264Cpu::new(stream)?)),
        Codec::Av1 => Ok(Box::new(sw::av1::Av1Cpu::new(stream)?)),
        c => Err(Error::Unsupported(format!("no CPU decoder for {c} yet"))),
    }
}
