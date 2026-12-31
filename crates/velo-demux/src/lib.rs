//! Container demuxers: Matroska/WebM, MP4/MOV, and the two of MPEG.

mod bits;
mod chapters;
mod disc;
mod ebml;
mod hls;
mod mend;
mod mkv;
mod mp4;
mod mpeg;
mod packed;
mod ps;
mod samples;
mod source;
mod ts;

use std::path::Path;

use velo_core::{Demuxer, Error, Result};

pub use hls::{HlsDemuxer, set_screen};
pub use mkv::MkvDemuxer;
pub use mp4::Mp4Demuxer;
pub use ps::PsDemuxer;
pub use source::{Net, Source, address};
pub use ts::TsDemuxer;
pub use velo_net::{State, Stream, Url};

/// Opens a file or an address, picking the demuxer from the first bytes and not
/// from the name.
pub fn open(path: &Path) -> Result<Box<dyn Demuxer>> {
    Ok(open_media(path)?.0)
}

/// The same, with what it is loaded with if it comes over the network.
pub fn open_media(path: &Path) -> Result<(Box<dyn Demuxer>, Option<Net>)> {
    let source = Source::open(path)?;
    let Some(stream) = source.stream().cloned() else { return Ok((open_beside(source, disc::Disc::next_to(path))?, None)) };
    let mut head = [0; 16];
    let n = stream.read_at(&mut head, 0)?;
    if velo_net::Playlist::is_one(&head[..n]) {
        let (d, net) = HlsDemuxer::open(&stream)?;
        return Ok((Box::new(d), Some(net)));
    }
    match open_source(source) {
        Ok(d) => Ok((d, Some(Net::File(stream)))),
        // It is not the file that is damaged.
        Err(e) => Err(stream.broken().map_or(e, |why| std::io::Error::other(why).into())),
    }
}

fn is_mp4(head: &[u8]) -> bool {
    let known = [b"ftyp", b"styp", b"moov", b"moof", b"mdat", b"free", b"wide", b"sidx", b"emsg", b"prft"];
    head.get(4..8).is_some_and(|name| known.iter().any(|k| *k == name))
}

pub fn open_source(source: Source) -> Result<Box<dyn Demuxer>> {
    open_beside(source, None)
}

/// `disc` is what lies next to the file about it.
fn open_beside(source: Source, disc: Option<disc::Disc>) -> Result<Box<dyn Demuxer>> {
    let mut head = [0u8; 204 * 9];
    let n = source.read_at(&mut head, 0)?;
    if n >= 4 && head[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
        return Ok(Box::new(MkvDemuxer::open(source)?));
    }
    if is_mp4(&head[..n]) {
        return Ok(Box::new(Mp4Demuxer::open(source)?));
    }
    if ps::is_program_stream(&head[..n]) {
        return Ok(Box::new(PsDemuxer::open(source, disc)?));
    }
    if ts::layout(&head[..n]).is_some() {
        return Ok(Box::new(TsDemuxer::open(source)?));
    }
    Err(Error::Unsupported("unknown container".into()))
}
