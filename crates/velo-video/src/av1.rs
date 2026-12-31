//! What an AV1 stream says about itself, as far as it has to be known before
//! the graphics card decodes it.

use cros_codecs::codec::av1::parser::{BitDepth, ObuAction, ObuType, ParsedObu, Parser, Profile};
use velo_core::Codes;

pub struct Sequence {
    pub codes: Codes,
    /// 4:2:0 with 8 or 10 bits, which is what graphics cards decode.
    pub usual: bool,
}

/// Reads the sequence header, if there is one in `units`: a packet, or what
/// the container gives for the start of the stream.
pub fn sequence(mut units: &[u8]) -> Option<Sequence> {
    let mut parser = Parser::default();
    while !units.is_empty() {
        let used = match parser.read_obu(units).ok()? {
            ObuAction::Drop(used) => used as usize,
            ObuAction::Process(unit) if unit.header.obu_type == ObuType::SequenceHeader => {
                let ParsedObu::SequenceHeader(s) = parser.parse_obu(unit).ok()? else { return None };
                let c = &s.color_config;
                let codes = Codes {
                    primaries: c.color_primaries as u8,
                    transfer: c.transfer_characteristics as u8,
                    matrix: c.matrix_coefficients as u8,
                    full_range: Some(c.color_range),
                };
                let usual = s.seq_profile == Profile::Profile0 && s.bit_depth != BitDepth::Depth12;
                return Some(Sequence { codes, usual: usual && !c.mono_chrome });
            }
            ObuAction::Process(unit) => unit.bytes_used,
        };
        units = units.get(used..).filter(|_| used > 0)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_of_real_encoders() {
        // libaom: behind an empty delimiter, nothing said about the colours.
        let said = sequence(&[0x12, 0, 0x0a, 11, 0, 0, 0, 12, 0xc4, 0xff, 0x67, 0x36, 0xbe, 0x40, 0x10]).unwrap();
        assert!(said.usual);
        assert_eq!((said.codes.matrix, said.codes.full_range), (2, Some(false)));
        // The same without colours in the picture.
        let grey = sequence(&[0x0a, 11, 0, 0, 0, 12, 0xc4, 0xff, 0x67, 0x36, 0xbe, 0x68, 0x80]).unwrap();
        assert!(!grey.usual);
        // SVT-AV1: HDR with ten bits, its length left out.
        let hdr = sequence(&[0x08, 2, 0, 0, 5, 0x61, 0xe7, 0xf6, 0x60, 0x17, 0xc2, 0x84, 0x88, 0x04, 0x82]).unwrap();
        assert!(hdr.usual);
        assert_eq!(hdr.codes, Codes { primaries: 9, transfer: 16, matrix: 9, full_range: Some(false) });
    }

    #[test]
    fn nothing_and_nonsense_have_no_sequence() {
        for units in [&[][..], &[0x12, 0], &[0x0a], &[0x0a, 40, 0, 0], &[0x0a, 0], &[0xff; 9], &[0x32, 1, 0x10]] {
            assert!(sequence(units).is_none(), "{units:x?}");
        }
    }
}
