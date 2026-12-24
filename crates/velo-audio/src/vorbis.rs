//! Vorbis.

use lewton::audio::{PreviousWindowRight, read_audio_packet_generic};
use lewton::header::{IdentHeader, SetupHeader, read_header_ident, read_header_setup};
use velo_core::{Error, Result};

pub struct Vorbis {
    ident: IdentHeader,
    setup: SetupHeader,
    /// The end of the packet before, which overlaps the next one.
    before: PreviousWindowRight,
    pub rate: u32,
}

/// The three headers as Matroska keeps them: their number less one, the
/// lengths of all but the last, and then the headers themselves.
fn headers(b: &[u8]) -> Option<[&[u8]; 3]> {
    let (&2, mut rest) = b.split_first()? else { return None };
    let mut length = || {
        let mut n = 0usize;
        loop {
            let (&v, r) = rest.split_first()?;
            rest = r;
            n += v as usize;
            if v < 255 {
                return Some(n);
            }
        }
    };
    let (first, second) = (length()?, length()?);
    let (ident, rest) = rest.split_at_checked(first)?;
    let (comment, setup) = rest.split_at_checked(second)?;
    Some([ident, comment, setup])
}

impl Vorbis {
    pub fn new(b: &[u8]) -> Result<Self> {
        let bad = |e: &dyn std::fmt::Display| Error::Malformed(format!("vorbis: {e}"));
        let [ident, _, setup] = headers(b).ok_or_else(|| bad(&"headers are damaged"))?;
        let ident = read_header_ident(ident).map_err(|e| bad(&e))?;
        let sizes = (ident.blocksize_0, ident.blocksize_1);
        let setup = read_header_setup(setup, ident.audio_channels, sizes).map_err(|e| bad(&e))?;
        let rate = ident.audio_sample_rate;
        Ok(Self { ident, setup, before: PreviousWindowRight::new(), rate })
    }

    /// The samples of each channel. The first packet only prepares the next.
    pub fn decode(&mut self, data: &[u8]) -> Result<Vec<Vec<f32>>> {
        read_audio_packet_generic(&self.ident, &self.setup, data, &mut self.before)
            .map_err(|e| Error::Decode(format!("vorbis: {e}")))
    }

    pub fn reset(&mut self) {
        self.before = PreviousWindowRight::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_are_split() {
        let mut b = vec![2, 3, 255, 1];
        b.extend([1; 3]);
        b.extend([2; 256]);
        b.extend([3; 5]);
        let h = headers(&b).unwrap();
        assert_eq!(h.map(<[u8]>::len), [3, 256, 5]);
        assert_eq!((h[1][255], h[2][0]), (2, 3));
        assert!(headers(&b[..100]).is_none());
        assert!(headers(&[2, 255]).is_none());
        assert!(headers(&[]).is_none());
    }
}
