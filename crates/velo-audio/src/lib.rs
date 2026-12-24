//! Audio: pure-Rust decoding (symphonia) and device output (cpal), which
//! also provides the master clock for A/V sync.

mod decode;
mod output;
pub mod stretch;

pub use decode::AudioDecoder;
pub use output::{AudioOutput, AudioSink, MAX_VOLUME, Push};
