//! Compressed audio packets to interleaved `f32` samples (symphonia, pure Rust).

use velo_core::{Codec, Error, Extradata, Micros, Packet, Result, StreamInfo};
use symphonia_core::audio::Channels;
use symphonia_core::codecs::audio::well_known::*;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder as SymDecoder, AudioDecoderOptions};
use symphonia_core::units::{Duration, Timestamp};

pub struct AudioDecoder {
    inner: Box<dyn SymDecoder>,
    /// Interleaved samples of the last decoded packet.
    samples: Vec<f32>,
    pub rate: u32,
    pub channels: usize,
}

impl AudioDecoder {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let mut p = AudioCodecParameters::new();
        p.with_sample_rate(s.sample_rate.max(1));
        if s.channels > 0 {
            p.with_channels(Channels::Discrete(s.channels));
        }
        let extra = match &s.extradata {
            Extradata::AudioSpecificConfig(d) | Extradata::Raw(d) => Some(d.clone()),
            _ => None,
        };
        if let Some(d) = extra {
            p.with_extra_data(d.into_boxed_slice());
        }
        let opts = AudioDecoderOptions::default();
        let sym = |e: symphonia_core::errors::Error| Error::Decode(format!("{}: {e}", s.codec));
        let inner: Box<dyn SymDecoder> = match s.codec {
            Codec::Aac => {
                p.for_codec(CODEC_ID_AAC);
                Box::new(symphonia_codec_aac::AacDecoder::try_new(&p, &opts).map_err(sym)?)
            }
            Codec::Opus => {
                p.for_codec(CODEC_ID_OPUS);
                Box::new(symphonia_opus::OpusDecoder::try_new(&p, &opts).map_err(sym)?)
            }
            Codec::Vorbis => {
                p.for_codec(CODEC_ID_VORBIS);
                Box::new(symphonia_codec_vorbis::VorbisDecoder::try_new(&p, &opts).map_err(sym)?)
            }
            Codec::Flac => {
                p.for_codec(CODEC_ID_FLAC);
                Box::new(symphonia_bundle_flac::FlacDecoder::try_new(&p, &opts).map_err(sym)?)
            }
            Codec::Mp2 | Codec::Mp3 => {
                p.for_codec(if s.codec == Codec::Mp2 { CODEC_ID_MP2 } else { CODEC_ID_MP3 });
                Box::new(symphonia_bundle_mp3::MpaDecoder::try_new(&p, &opts).map_err(sym)?)
            }
            c => return Err(Error::Unsupported(format!("audio codec {c}"))),
        };
        Ok(Self { inner, samples: Vec::new(), rate: s.sample_rate, channels: s.channels.max(1) as usize })
    }

    /// Decodes one packet. Returns its interleaved samples, start time,
    /// channel count and sample rate; corrupt packets yield nothing.
    pub fn decode(&mut self, p: &Packet) -> Option<(&[f32], Micros, usize, u32)> {
        let packet = symphonia_core::packet::Packet::new(0, Timestamp::new(0), Duration::new(0), p.data.as_slice());
        match self.inner.decode(&packet) {
            Ok(buf) => {
                let spec = buf.spec();
                self.rate = spec.rate();
                self.channels = spec.channels().count().max(1);
                self.samples.clear();
                buf.copy_to_vec_interleaved(&mut self.samples);
                Some((&self.samples, p.pts, self.channels, self.rate))
            }
            Err(e) => {
                log::debug!("audio packet dropped: {e}");
                None
            }
        }
    }

    pub fn reset(&mut self) {
        self.inner.reset();
    }
}
