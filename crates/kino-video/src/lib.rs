//! Video decoders. `open` picks the best one available for a stream.

pub mod nal;
mod reorder;
pub mod sw;

use kino_core::{Codec, Error, Result, StreamInfo, VideoDecoder};

/// Where decoding happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// GPU when it supports the stream, otherwise CPU.
    #[default]
    Auto,
    Gpu,
    Cpu,
}

pub fn open(stream: &StreamInfo, mode: Mode) -> Result<Box<dyn VideoDecoder>> {
    if mode == Mode::Gpu {
        return Err(Error::Unsupported("GPU decoding is not built yet".into()));
    }
    match stream.codec {
        Codec::H264 => Ok(Box::new(sw::h264::H264Cpu::new(stream)?)),
        c => Err(Error::Unsupported(format!("no decoder for {c}"))),
    }
}
