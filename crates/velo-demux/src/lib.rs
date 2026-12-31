//! Container demuxers: Matroska/WebM, MP4/MOV, and the two of MPEG.

mod bits;
mod chapters;
mod ebml;
mod mend;
mod mkv;
mod mp4;
mod mpeg;
mod ps;
mod samples;
mod source;
mod ts;

use std::path::Path;

use velo_core::{Demuxer, Error, Result};

pub use mkv::MkvDemuxer;
pub use mp4::Mp4Demuxer;
pub use ps::PsDemuxer;
pub use source::{Source, address};
pub use ts::TsDemuxer;
pub use velo_net::{State, Stream, Url};

/// Opens a file or an address, picking the demuxer from the first bytes and not
/// from the name.
pub fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    open_source(Source::open(path)?)
}

pub fn open_source(source: Source) -> Result<Box<dyn Demuxer>> {
    let mut head = [0u8; 204 * 9];
    let n = source.read_at(&mut head, 0)?;
    if n >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        return Ok(Box::new(MkvDemuxer::open(source)?));
    }
    if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide") {
        return Ok(Box::new(Mp4Demuxer::open(source)?));
    }
    if ps::is_program_stream(&head[..n]) {
        return Ok(Box::new(PsDemuxer::open(source)?));
    }
    if ts::layout(&head[..n]).is_some() {
        return Ok(Box::new(TsDemuxer::open(source)?));
    }
    Err(Error::Unsupported("unknown container".into()))
}
