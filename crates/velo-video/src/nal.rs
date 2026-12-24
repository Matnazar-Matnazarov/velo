//! Length-prefixed (avcC/hvcC) to Annex-B conversion.

use velo_core::{Error, Result};

const START: [u8; 4] = [0, 0, 0, 1];

/// Parameter sets and NAL length size from an `avcC` record.
pub fn parse_avcc(rec: &[u8]) -> Result<(usize, Vec<u8>)> {
    let bad = || Error::Malformed("avcC record".into());
    if rec.len() < 7 || rec[0] != 1 {
        return Err(bad());
    }
    let len_size = (rec[4] & 3) as usize + 1;
    let mut out = Vec::new();
    let mut i = 5;
    for group in 0..2 {
        let count = if group == 0 { rec[i] & 0x1f } else { rec[i] } as usize;
        i += 1;
        for _ in 0..count {
            let n = u16::from_be_bytes([*rec.get(i).ok_or_else(bad)?, *rec.get(i + 1).ok_or_else(bad)?]) as usize;
            i += 2;
            out.extend_from_slice(&START);
            out.extend_from_slice(rec.get(i..i + n).ok_or_else(bad)?);
            i += n;
        }
        if i >= rec.len() {
            break;
        }
    }
    Ok((len_size, out))
}

/// Parameter sets and NAL length size from an `hvcC` record.
pub fn parse_hvcc(rec: &[u8]) -> Result<(usize, Vec<u8>)> {
    let bad = || Error::Malformed("hvcC record".into());
    if rec.len() < 23 {
        return Err(bad());
    }
    let len_size = (rec[21] & 3) as usize + 1;
    let mut out = Vec::new();
    let mut i = 23;
    for _ in 0..rec[22] {
        i += 1; // array type
        let n = u16::from_be_bytes([*rec.get(i).ok_or_else(bad)?, *rec.get(i + 1).ok_or_else(bad)?]) as usize;
        i += 2;
        for _ in 0..n {
            let len = u16::from_be_bytes([*rec.get(i).ok_or_else(bad)?, *rec.get(i + 1).ok_or_else(bad)?]) as usize;
            i += 2;
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(rec.get(i..i + len).ok_or_else(bad)?);
            i += len;
        }
    }
    Ok((len_size, out))
}

/// Appends the NAL units of a length-prefixed packet to `out` with start codes.
pub fn to_annex_b(data: &[u8], len_size: usize, out: &mut Vec<u8>) -> Result<()> {
    let mut i = 0;
    while i + len_size <= data.len() {
        let n = data[i..i + len_size].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        i += len_size;
        let nal = data.get(i..i + n).ok_or_else(|| Error::Malformed("NAL length past packet end".into()))?;
        out.extend_from_slice(&START);
        out.extend_from_slice(nal);
        i += n;
    }
    Ok(())
}

/// Whether an access unit can be skipped without harming later pictures:
/// every coded slice in it is a non-reference picture. `len_size` is the
/// NAL length prefix size, or `None` for Annex-B start codes.
pub fn disposable(data: &[u8], len_size: Option<usize>, hevc: bool) -> bool {
    let mut any = false;
    let mut check = |nal: &[u8]| -> bool {
        let Some(&h) = nal.first() else { return true };
        if hevc {
            let t = (h >> 1) & 0x3f;
            if t <= 31 {
                any = true;
                // Sub-layer non-reference types are the even ones up to 14.
                return t <= 14 && t % 2 == 0;
            }
        } else {
            let t = h & 0x1f;
            if (1..=5).contains(&t) {
                any = true;
                return h & 0x60 == 0;
            }
        }
        true
    };
    match len_size {
        Some(n) => {
            let mut at = 0;
            while at + n <= data.len() {
                let len = data[at..at + n].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
                at += n;
                let Some(nal) = data.get(at..at + len) else { return false };
                if !check(nal) {
                    return false;
                }
                at += len;
            }
        }
        None => {
            // Split on 00 00 01 start codes.
            let mut starts = Vec::new();
            let mut i = 0;
            while i + 3 <= data.len() {
                if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    starts.push(i + 3);
                    i += 3;
                } else {
                    i += 1;
                }
            }
            for (k, &st) in starts.iter().enumerate() {
                let end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
                if !check(&data[st..end.max(st)]) {
                    return false;
                }
            }
        }
    }
    any
}

#[cfg(test)]
mod tests {
    #[test]
    fn non_reference_b_slices_are_disposable() {
        // 4-byte length prefix, H.264 non-IDR slice with nal_ref_idc 0 / 2.
        assert!(super::disposable(&[0, 0, 0, 2, 0x01, 0x88], Some(4), false));
        assert!(!super::disposable(&[0, 0, 0, 2, 0x41, 0x88], Some(4), false));
        // SEI only: nothing to judge, keep it.
        assert!(!super::disposable(&[0, 0, 0, 2, 0x06, 0x05], Some(4), false));
        // HEVC TRAIL_N (0) vs TRAIL_R (1).
        assert!(super::disposable(&[0, 0, 1, 0x00, 0x01, 0xaa], None, true));
        assert!(!super::disposable(&[0, 0, 1, 0x02, 0x01, 0xaa], None, true));
    }

    use super::*;

    #[test]
    fn avcc_round_trip() {
        // version 1, profile 100, len size 4, 1 SPS [0x67,0xAA], 1 PPS [0x68,0xBB]
        let rec = [1, 100, 0, 31, 0xff, 0xe1, 0, 2, 0x67, 0xaa, 1, 0, 2, 0x68, 0xbb];
        let (ls, ps) = parse_avcc(&rec).unwrap();
        assert_eq!(ls, 4);
        assert_eq!(ps, [0, 0, 0, 1, 0x67, 0xaa, 0, 0, 0, 1, 0x68, 0xbb]);
        let mut out = Vec::new();
        to_annex_b(&[0, 0, 0, 2, 0x65, 0x11, 0, 0, 0, 1, 0x06], 4, &mut out).unwrap();
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0x11, 0, 0, 0, 1, 0x06]);
    }

    #[test]
    fn truncated_packet_is_an_error() {
        let mut out = Vec::new();
        assert!(to_annex_b(&[0, 0, 0, 9, 1, 2], 4, &mut out).is_err());
    }
}
