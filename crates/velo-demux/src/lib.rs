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
mod ts;

use std::fs::File;
use std::io::Read;
use std::path::Path;

use velo_core::{Demuxer, Error, Result};

pub use mkv::MkvDemuxer;
pub use mp4::Mp4Demuxer;
pub use ps::PsDemuxer;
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
    if ps::is_program_stream(&head[..n]) {
        return Ok(Box::new(PsDemuxer::open(file)?));
    }
    if ts::layout(&head[..n]).is_some() {
        return Ok(Box::new(TsDemuxer::open(file)?));
    }
    Err(Error::Unsupported(format!("unknown container: {}", path.display())))
}

/// Reads until `b` is full or the file ends.
fn read_full(f: &mut File, b: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < b.len() {
        match f.read(&mut b[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}

/// Fills `buf` from `offset` on, whatever the file's own position is.
#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

/// Fills `buf` from `offset` on. This moves the file's own position, so
/// nothing else may rely on that.
#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = &mut buf[n..];
                offset += n as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
