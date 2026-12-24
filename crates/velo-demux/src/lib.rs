//! Container demuxers: Matroska/WebM and MP4/MOV.

mod bits;
mod mkv;
mod mp4;
mod samples;
mod ts;

use std::fs::File;
use std::io::Read;
use std::path::Path;

use velo_core::{Demuxer, Error, Result};

pub use mkv::MkvDemuxer;
pub use mp4::Mp4Demuxer;
pub use ts::TsDemuxer;

/// Opens a file, picking the demuxer from its first bytes (not its name).
pub fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    let mut head = [0u8; 204 * 9];
    let mut f = File::open(path)?;
    let n = f.read(&mut head)?;
    let file = File::open(path)?;
    if n >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        return Ok(Box::new(MkvDemuxer::open(file)?));
    }
    if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide") {
        return Ok(Box::new(Mp4Demuxer::open(file)?));
    }
    if ts::layout(&head[..n]).is_some() {
        return Ok(Box::new(TsDemuxer::open(file)?));
    }
    Err(Error::Unsupported(format!("unknown container: {}", path.display())))
}
