//! Compressed audio packets to interleaved `f32` samples, all in Rust. What
//! has more than two channels comes out mixed for the speakers there are.

use symphonia_core::audio::{Channels, Position};
use symphonia_core::codecs::audio::well_known::*;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder as SymDecoder, AudioDecoderOptions};
use symphonia_core::units::{Duration, Timestamp};
use velo_core::{Codec, Error, Extradata, Micros, Packet, PcmFormat, Result, StreamInfo};

use crate::aac::Aac;
use crate::dolby::Dolby;
use crate::dts::Dts;
use crate::mix::{Place, Speakers, mix};
use crate::truehd::TrueHd;
use crate::vorbis::Vorbis;

enum Inner {
    Aac(Box<Aac>),
    Dolby(Dolby),
    Dts(Dts),
    TrueHd(Box<TrueHd>),
    Vorbis(Box<Vorbis>),
    /// The format, and the channels in the file.
    Pcm(PcmFormat, usize),
    /// The decoder and where it puts more than two channels, if not in the
    /// order of their positions.
    Symphonia(Box<dyn SymDecoder>, fn(usize) -> Option<&'static [Place]>),
}

pub struct AudioDecoder {
    inner: Inner,
    /// Interleaved samples of the last decoded packet.
    samples: Vec<f32>,
    /// The same with all its channels, when there are more than two.
    all: Vec<f32>,
    pub rate: u32,
    /// Of what is decoded: 1, 2 or as many as there are speakers.
    pub channels: usize,
    /// What sound with more than two channels is mixed for.
    pub speakers: Speakers,
}

impl AudioDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let sym = |e: symphonia_core::errors::Error| Error::Decode(format!("{}: {e}", s.codec));
        let mut p = AudioCodecParameters::new();
        p.with_sample_rate(s.sample_rate.max(1));
        if s.channels > 0 {
            p.with_channels(Channels::Discrete(s.channels));
        }
        if let Extradata::Raw(d) = &s.extradata {
            p.with_extra_data(d.clone().into_boxed_slice());
        }
        let opts = AudioDecoderOptions::default();
        let mut rate = s.sample_rate;
        let inner = match s.codec {
            Codec::Aac => {
                let d = Aac::new(s)?;
                rate = d.rate();
                Inner::Aac(Box::new(d))
            }
            Codec::Ac3 | Codec::Eac3 => Inner::Dolby(Dolby::default()),
            Codec::Dts => Inner::Dts(Dts::default()),
            Codec::TrueHd => Inner::TrueHd(Box::default()),
            Codec::Pcm => match s.extradata {
                Extradata::Pcm(f) if matches!((f.bits, f.float), (8 | 16 | 24 | 32, false) | (32 | 64, true)) => {
                    Inner::Pcm(f, s.channels.max(1) as usize)
                }
                _ => return Err(Error::Unsupported("this kind of PCM sound".into())),
            },
            Codec::Opus => {
                p.for_codec(CODEC_ID_OPUS);
                Inner::Symphonia(Box::new(symphonia_opus::OpusDecoder::try_new(&p, &opts).map_err(sym)?), vorbis_places)
            }
            Codec::Vorbis => {
                let Extradata::Raw(headers) = &s.extradata else {
                    return Err(Error::Malformed("vorbis: no headers".into()));
                };
                let d = Vorbis::new(headers)?;
                rate = d.rate;
                Inner::Vorbis(Box::new(d))
            }
            Codec::Flac => {
                p.for_codec(CODEC_ID_FLAC);
                let d = symphonia_bundle_flac::FlacDecoder::try_new(&p, &opts).map_err(sym)?;
                Inner::Symphonia(Box::new(d), |_| None)
            }
            Codec::Mp2 | Codec::Mp3 => {
                p.for_codec(if s.codec == Codec::Mp2 { CODEC_ID_MP2 } else { CODEC_ID_MP3 });
                let d = symphonia_bundle_mp3::MpaDecoder::try_new(&p, &opts).map_err(sym)?;
                Inner::Symphonia(Box::new(d), |_| None)
            }
            c => return Err(Error::Unsupported(format!("audio codec {c}"))),
        };
        let channels = if matches!(inner, Inner::Dolby(_) | Inner::Dts(_)) { 2 } else { s.channels.clamp(1, 2) as usize };
        Ok(Self { inner, samples: Vec::new(), all: Vec::new(), rate, channels, speakers: Speakers::STEREO })
    }

    /// Decodes one packet. Returns its interleaved samples, start time,
    /// channel count and sample rate; corrupt packets yield nothing.
    pub fn decode(&mut self, p: &Packet) -> Option<(&[f32], Micros, usize, u32)> {
        self.samples.clear();
        match self.decode_into(&p.data) {
            Ok(()) => Some((&self.samples, p.pts, self.channels, self.rate)),
            // What came before the damage is still good.
            Err(e) if !self.samples.is_empty() => {
                log::debug!("audio packet cut short: {e}");
                Some((&self.samples, p.pts, self.channels, self.rate))
            }
            Err(e) => {
                log::debug!("audio packet dropped: {e}");
                None
            }
        }
    }

    /// What the last [`AudioDecoder::decode`] gave.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    fn decode_into(&mut self, data: &[u8]) -> Result<()> {
        let (out, to) = (&mut self.samples, self.speakers);
        let count = |n: usize| if n > 2 { to.count() } else { n };
        match &mut self.inner {
            Inner::Aac(d) => (self.channels, self.rate) = d.decode(data, to, out)?,
            Inner::Dolby(d) => (self.channels, self.rate) = d.decode(data, to, out)?,
            Inner::Dts(d) => (self.channels, self.rate) = d.decode(data, to, out)?,
            Inner::TrueHd(d) => {
                let mut rest = data;
                while !rest.is_empty() {
                    let channels = &mut self.channels;
                    let (rate, size) = d.decode(rest, |places, n, at| {
                        let now = count(places.len());
                        if *channels != now {
                            // What came before in this packet was of another kind.
                            out.clear();
                            *channels = now;
                        }
                        match places.len() {
                            ..=2 => out.extend((0..n).flat_map(|i| (0..now).map(move |c| at(c, i)))),
                            _ => mix(out, places, to, n, at),
                        }
                    })?;
                    self.rate = rate;
                    rest = &rest[size..];
                }
            }
            Inner::Vorbis(d) => {
                let planes = d.decode(data)?;
                self.channels = count(planes.len()).max(1);
                let samples = planes.iter().map(Vec::len).min().unwrap_or(0);
                match vorbis_places(planes.len()) {
                    Some(places) => mix(out, places, to, samples, |c, i| planes[c][i]),
                    None => out.extend((0..samples).flat_map(|i| planes.iter().take(2).map(move |p| p[i]))),
                }
            }
            Inner::Pcm(f, n) => {
                self.channels = count(*n);
                if *n <= 2 {
                    pcm(out, *f, data);
                } else {
                    self.all.clear();
                    pcm(&mut self.all, *f, data);
                    mix_by_count(out, &self.all, *n, to);
                }
            }
            Inner::Symphonia(d, order) => {
                let packet = symphonia_core::packet::Packet::new(0, Timestamp::new(0), Duration::new(0), data);
                let buf = d.decode(&packet).map_err(|e| Error::Decode(e.to_string()))?;
                let spec = buf.spec();
                let n = spec.channels().count().max(1);
                (self.rate, self.channels) = (spec.rate(), count(n));
                if n <= 2 {
                    buf.copy_to_vec_interleaved(out);
                    return Ok(());
                }
                let places = order(n).map(<[_]>::to_vec).or_else(|| match spec.channels() {
                    Channels::Positioned(p) => Some(positions(*p)),
                    _ => None,
                });
                self.all.clear();
                buf.copy_to_vec_interleaved(&mut self.all);
                let s = &self.all;
                match places {
                    Some(p) => mix(out, &p, to, s.len() / n, |c, i| s[i * n + c]),
                    None => mix_by_count(out, s, n, to),
                }
            }
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        match &mut self.inner {
            Inner::Aac(d) => d.reset(),
            Inner::Dolby(d) => d.reset(),
            Inner::Dts(d) => d.reset(),
            Inner::TrueHd(d) => d.reset(),
            Inner::Vorbis(d) => d.reset(),
            Inner::Pcm(..) => {}
            Inner::Symphonia(d, _) => d.reset(),
        }
    }
}

/// Channels in the order of their positions, as in WAV files.
fn positions(p: Position) -> Vec<Place> {
    let of = |one: Position| match one {
        Position::FRONT_LEFT | Position::FRONT_LEFT_CENTER | Position::TOP_FRONT_LEFT => Place::Left,
        Position::FRONT_RIGHT | Position::FRONT_RIGHT_CENTER | Position::TOP_FRONT_RIGHT => Place::Right,
        Position::FRONT_CENTER | Position::TOP_FRONT_CENTER => Place::Centre,
        Position::SIDE_LEFT | Position::TOP_SIDE_LEFT => Place::SideLeft,
        Position::SIDE_RIGHT | Position::TOP_SIDE_RIGHT => Place::SideRight,
        Position::REAR_LEFT | Position::TOP_REAR_LEFT => Place::BackLeft,
        Position::REAR_RIGHT | Position::TOP_REAR_RIGHT => Place::BackRight,
        Position::LFE1 | Position::LFE2 => Place::Low,
        _ => Place::Back,
    };
    p.iter().map(of).collect()
}

use Place::{
    Back as B, BackLeft as BL, BackRight as BR, Centre as C, Left as L, Low as LFE, Right as R, SideLeft as SL,
    SideRight as SR,
};

/// The order of channels in Vorbis, and in Opus (RFC 7845).
fn vorbis_places(n: usize) -> Option<&'static [Place]> {
    Some(match n {
        3 => &[L, C, R],
        4 => &[L, R, SL, SR],
        5 => &[L, C, R, SL, SR],
        6 => &[L, C, R, SL, SR, LFE],
        7 => &[L, C, R, SL, SR, B, LFE],
        8 => &[L, C, R, SL, SR, BL, BR, LFE],
        _ => return None,
    })
}

/// What `n` channels usually are when nothing says so.
fn mix_by_count(out: &mut Vec<f32>, s: &[f32], n: usize, to: Speakers) {
    let places: &[Place] = match n {
        3 => &[L, R, C],
        4 => &[L, R, SL, SR],
        5 => &[L, R, C, SL, SR],
        6 => &[L, R, C, LFE, SL, SR],
        7 => &[L, R, C, LFE, B, SL, SR],
        8 => &[L, R, C, LFE, BL, BR, SL, SR],
        // Microphones of a recorder, for one.
        _ => &[L, R],
    };
    mix(out, places, to, s.len() / n, |c, i| s[i * n + c]);
}

/// Samples as they are in the file.
fn pcm(out: &mut Vec<f32>, f: PcmFormat, data: &[u8]) {
    let size = f.bits as usize / 8;
    out.extend(data.chunks_exact(size).map(|b| {
        // The bytes at the top of a wider number, the most significant first.
        let mut top = [0u8; 8];
        for (i, t) in top[..size].iter_mut().enumerate() {
            *t = if f.big_endian { b[i] } else { b[size - 1 - i] };
        }
        let raw = u64::from_be_bytes(top);
        match (f.float, f.bits) {
            (true, 32) => f32::from_bits((raw >> 32) as u32),
            (true, _) => f64::from_bits(raw) as f32,
            _ => {
                let raw = if f.signed { raw } else { raw ^ 1 << 63 };
                (raw as i64 >> 32) as f32 / 2_147_483_648.0
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncompressed_samples_of_every_kind() {
        let read = |bits, big_endian, float, signed, data: &[u8]| {
            let mut v = Vec::new();
            pcm(&mut v, PcmFormat { bits, big_endian, float, signed }, data);
            v
        };
        assert_eq!(read(16, false, false, true, &[0, 0x40, 0, 0xc0]), [0.5, -0.5]);
        assert_eq!(read(16, true, false, true, &[0x40, 0, 0xc0, 0]), [0.5, -0.5]);
        assert_eq!(read(24, false, false, true, &[0, 0, 0x40]), [0.5]);
        assert_eq!(read(24, true, false, true, &[0xc0, 0, 0]), [-0.5]);
        assert_eq!(read(8, false, false, false, &[128, 192, 64]), [0.0, 0.5, -0.5]);
        assert_eq!(read(32, false, true, true, &0.25f32.to_le_bytes()), [0.25]);
        assert_eq!(read(64, true, true, true, &(-0.25f64).to_be_bytes()), [-0.25]);
        // A cut-off sample at the end is left out.
        assert_eq!(read(16, false, false, true, &[0, 0x40, 1]).len(), 1);
    }
}
