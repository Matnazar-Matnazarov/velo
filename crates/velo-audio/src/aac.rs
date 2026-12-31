//! AAC, HE-AAC and HE-AAC v2.

use ruaac::{AacDecoder, AudioSpecificConfig, ChannelPosition};
use velo_core::{Error, Extradata, Result, StreamInfo};

use crate::mix::{Place, Speakers, mix};

/// Packets in which to look for what the file does not announce.
const LOOK_AT: u32 = 64;
/// Channels and samples of the largest packet.
const LARGEST: usize = 16 * 2048;

pub struct Aac {
    decoder: AacDecoder,
    /// Samples channel by channel.
    planes: Vec<f32>,
    seen: u32,
}

fn bad(e: impl std::fmt::Display) -> Error {
    Error::Decode(format!("aac: {e}"))
}

fn place(p: &ChannelPosition) -> Place {
    use ChannelPosition::*;
    match p {
        FrontLeft | FrontLeftOfCenter | TopFrontLeft => Place::Left,
        FrontRight | FrontRightOfCenter | TopFrontRight => Place::Right,
        FrontCenter => Place::Centre,
        SideLeft => Place::SideLeft,
        SideRight => Place::SideRight,
        BackLeft => Place::BackLeft,
        BackRight => Place::BackRight,
        Lfe => Place::Low,
        _ => Place::Back,
    }
}

impl Aac {
    pub fn new(s: &StreamInfo) -> Result<Self> {
        let config = match &s.extradata {
            Extradata::AudioSpecificConfig(d) => AudioSpecificConfig::parse(d),
            // Eight channels have the number 7.
            _ => AudioSpecificConfig::lc(s.sample_rate, if s.channels == 8 { 7 } else { s.channels.clamp(1, 6) as u8 }),
        };
        let decoder = AacDecoder::new(&config.map_err(bad)?).map_err(bad)?;
        Ok(Self { decoder, planes: vec![0.0; LARGEST], seen: 0 })
    }

    /// Of what comes out, as far as can be told before the first packet.
    pub fn rate(&self) -> u32 {
        match self.decoder.sample_rate() {
            // So low a rate is that of HE-AAC which is not announced: it
            // comes out twice as high.
            r if r <= 24_000 => r * 2,
            r => r,
        }
    }

    /// Decodes a packet into `out`; more than two channels for the speakers in
    /// `to`. Returns the channels it has then, and the sample rate.
    pub fn decode(&mut self, data: &[u8], to: Speakers, out: &mut Vec<f32>) -> Result<(usize, u32)> {
        if self.seen < LOOK_AT {
            self.seen += 1;
            self.look(data);
        }
        let got = self.decoder.decode(data, &mut self.planes).map_err(bad)?;
        let (n, planes) = (got.samples, &self.planes);
        match got.channels {
            0 => return Err(bad("no channels")),
            1 => out.extend_from_slice(&planes[..n]),
            2 => out.extend((0..n).flat_map(|i| [planes[i], planes[n + i]])),
            _ => {
                let places: Vec<Place> = self.decoder.channel_layout().iter().map(place).collect();
                mix(out, &places, to, n, |c, i| planes[c * n + i]);
            }
        }
        Ok((if got.channels > 2 { to.count() } else { got.channels }, got.sample_rate))
    }

    /// Files often do not say that they have the upper half of the sound (SBR)
    /// or stereo made from one channel (PS), which is found in the packets.
    fn look(&mut self, data: &[u8]) {
        let config = self.decoder.config();
        if self.decoder.sample_rate() != config.sample_rate() && self.decoder.channels() != 1 {
            return;
        }
        match config.detect_sbr([data]) {
            Ok(found) if found != *config => {
                if let Ok(d) = AacDecoder::new(&found) {
                    log::debug!("aac: {} Hz, {} channels after all", found.output_sample_rate(), found.channels());
                    self.decoder = d;
                }
            }
            _ => {}
        }
    }

    pub fn reset(&mut self) {
        self.decoder.reset();
    }
}
