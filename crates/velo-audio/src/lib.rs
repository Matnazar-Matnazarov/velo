//! Audio: pure-Rust decoding and device output (cpal), which also provides the
//! master clock for A/V sync.

mod aac;
mod decode;
mod dolby;
mod dts;
mod mix;
mod output;
mod resample;
mod truehd;
mod vorbis;
pub mod stretch;

pub use decode::AudioDecoder;
pub use mix::Speakers;
pub use output::{AudioOutput, AudioSink, MAX_VOLUME, ManualDevice, Push};
