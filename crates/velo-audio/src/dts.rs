//! DTS. Its core is decoded, which every kind but DTS Express has: DTS-HD adds
//! to it what is lost, and more channels.

use oxideav_dts::{CoreStreamDecoder, parse_frame_header};
use velo_core::{Error, Result};

use crate::mix::{Place, Speakers, mix};

const SYNC: [u8; 4] = [0x7f, 0xfe, 0x80, 0x01];

/// The channels of an arrangement (AMODE) in the order they are coded in.
fn places(mode: u8) -> &'static [Place] {
    use Place::{Back as B, Centre as C, Left as L, Right as R, SideLeft as SL, SideRight as SR};
    match mode {
        0 => &[C],
        1..=4 => &[L, R],
        5 => &[C, L, R],
        6 => &[L, R, B],
        7 => &[C, L, R, B],
        8 => &[L, R, SL, SR],
        9 => &[C, L, R, SL, SR],
        10 => &[SL, SR, L, R, SL, SR],
        11 => &[C, L, R, SL, SR, C],
        12 => &[C, B, L, R, SL, SR],
        13 => &[SL, C, SR, L, R, SL, SR],
        14 => &[SL, SR, L, R, SL, SL, SR, SR],
        _ => &[SL, C, SR, L, R, SL, B, SR],
    }
}

#[derive(Default)]
pub struct Dts {
    inner: Option<CoreStreamDecoder>,
}

impl Dts {
    /// Decodes a packet into `out`, for the speakers in `to` or, if it has no
    /// more channels, for two. Returns how many it was for and the sample rate.
    pub fn decode(&mut self, mut data: &[u8], to: Speakers, out: &mut Vec<f32>) -> Result<(usize, u32)> {
        const RATES: [u32; 16] = [0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0];
        let bad = |e: &dyn std::fmt::Display| Error::Decode(format!("dts: {e}"));
        let (mut rate, mut speakers) = (0, 0);
        while data.starts_with(&SYNC) {
            let h = parse_frame_header(data).map_err(|e| bad(&e))?;
            let Some(frame) = data.get(..h.frame_size_bytes as usize).filter(|f| !f.is_empty()) else { break };
            data = &data[frame.len()..];
            let places = places(h.amode);
            let n = places.len();
            if self.inner.as_ref().is_none_or(|d| d.channel_count() != n) {
                self.inner = Some(CoreStreamDecoder::new(n));
            }
            let decoder = self.inner.as_mut().expect("made above");
            let mut planes = decoder.decode_frame(frame, &h).map_err(|e| bad(&e))?;
            if planes.len() != n {
                return Err(bad(&"channels missing"));
            }
            let samples = planes.iter().map(Vec::len).min().unwrap_or(0);
            let mut places = places.to_vec();
            // The low effects come apart from the others.
            let mut low = decoder.take_last_lfe_pcm();
            if !low.is_empty() {
                low.resize(samples, 0);
                planes.push(low);
                places.push(Place::Low);
            }
            let count = if places.len() > 2 { to.count() } else { 2 };
            if speakers != 0 && speakers != count {
                break;
            }
            speakers = count;
            let at = |c: usize, i: usize| planes[c][i] as f32 / 2_147_483_648.0;
            match places.len() {
                1 => out.extend((0..samples).flat_map(|i| [at(0, i); 2])),
                2 => out.extend((0..samples).flat_map(|i| [at(0, i), at(1, i)])),
                _ => mix(out, &places, to, samples, at),
            }
            rate = RATES[h.sfreq_index as usize & 15];
        }
        if rate == 0 { Err(bad(&"no core")) } else { Ok((speakers, rate)) }
    }

    pub fn reset(&mut self) {
        self.inner = None;
    }
}
