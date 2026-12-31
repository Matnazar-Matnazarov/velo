//! AC-3 and E-AC-3 (Dolby Digital and Dolby Digital Plus).

use velo_core::{Error, Result};
use zvidlib_ac3_decoder::{SoftwareEac3Decoder, parse_ac3_frame_header, parse_eac3_frame_header};
use zvidlib_core::{AudioDecoder as _, CancellationToken, EncodedAudioSample, Limits, SampleRange};

use crate::mix::{Place, Speakers, mix};

/// What a frame says about itself.
struct Frame {
    size: usize,
    rate: u32,
    channels: u16,
    samples: u32,
    mode: u8,
    lfe: bool,
    /// Whether it is the main programme. Others are commentary, or channels
    /// beyond 5.1 whose sound is already mixed into the main ones.
    main: bool,
}

fn frame(b: &[u8]) -> Option<Frame> {
    if let Ok(h) = parse_ac3_frame_header(b) {
        return Some(Frame {
            size: h.frame_bytes,
            rate: h.sample_rate,
            channels: h.channels,
            samples: 1536,
            mode: h.acmod,
            lfe: h.lfe,
            main: true,
        });
    }
    let h = parse_eac3_frame_header(b).ok()?;
    Some(Frame {
        size: h.frame_bytes,
        rate: h.sample_rate,
        channels: h.channels,
        samples: h.samples(),
        mode: h.acmod,
        lfe: h.lfe,
        main: !h.is_dependent() && h.substream_id == 0,
    })
}

/// The channels of a coding mode in the order the decoder gives them.
fn places(mode: u8, lfe: bool) -> Vec<Place> {
    let mut v = match mode {
        1 => vec![Place::Centre],
        3 | 5 | 7 => vec![Place::Left, Place::Right, Place::Centre],
        _ => vec![Place::Left, Place::Right],
    };
    if lfe {
        v.push(Place::Low);
    }
    match mode {
        4 | 5 => v.push(Place::Back),
        6 | 7 => v.extend([Place::SideLeft, Place::SideRight]),
        _ => {}
    }
    v
}

#[derive(Default)]
pub struct Dolby {
    /// The decoder, for this many channels at this rate.
    inner: Option<(SoftwareEac3Decoder, u16, u32)>,
}

impl Dolby {
    /// Decodes a packet into `out`, for the speakers in `to` or, if it has no
    /// more channels, for two. Returns how many it was for and the sample rate.
    pub fn decode(&mut self, mut data: &[u8], to: Speakers, out: &mut Vec<f32>) -> Result<(usize, u32)> {
        let (mut rate, mut speakers) = (0, 0);
        while let Some(f) = frame(data) {
            let Some(bytes) = data.get(..f.size).filter(|_| f.size > 0) else { break };
            data = &data[f.size..];
            if !f.main {
                continue;
            }
            // Broadcasts change between a film and its commercials.
            if self.inner.as_ref().is_none_or(|i| (i.1, i.2) != (f.channels, f.rate)) {
                let d = SoftwareEac3Decoder::new(f.channels, f.rate, Limits::default());
                self.inner = Some((d.map_err(|e| Error::Unsupported(e.to_string()))?, f.channels, f.rate));
            }
            let (decoder, ..) = self.inner.as_mut().expect("made above");
            let range = SampleRange::new(0, f.samples as u64).map_err(|e| Error::Decode(e.to_string()))?;
            let sample = EncodedAudioSample { decoded_range: range, data: bytes.to_vec() };
            let got = decoder.decode(&sample, &CancellationToken::new()).map_err(|e| Error::Decode(e.to_string()))?;
            let n = f.channels as usize;
            let wide = n > 2 || f.lfe;
            let count = if wide { to.count() } else { 2 };
            if speakers != 0 && speakers != count {
                // The rest is of another kind; it is heard from the next packet on.
                break;
            }
            speakers = count;
            let s = &got.samples;
            if n == 1 {
                out.extend(s.iter().flat_map(|&s| [s, s]));
            } else if !wide {
                out.extend_from_slice(s);
            } else {
                mix(out, &places(f.mode, f.lfe), to, s.len() / n, |c, i| s[i * n + c]);
            }
            rate = f.rate;
        }
        if rate == 0 { Err(Error::Decode("no AC-3 frame".into())) } else { Ok((speakers, rate)) }
    }

    pub fn reset(&mut self) {
        if let Some((d, ..)) = &mut self.inner {
            let _ = d.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_has_a_place_for_each_channel() {
        for (mode, n) in [(0, 2), (1, 1), (2, 2), (3, 3), (4, 3), (5, 4), (6, 4), (7, 5)] {
            assert_eq!(places(mode, false).len(), n);
            assert_eq!(places(mode, true).len(), n + 1);
        }
    }
}
