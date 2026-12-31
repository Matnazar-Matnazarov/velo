//! Subtitles: reading them, and drawing them as pictures that lie over the
//! video.

mod cue;
mod draw;
mod dvb;
mod dvd;
mod files;
mod fonts;
mod image;
mod packets;
mod pgs;
mod shape;
mod stage;
mod style;

pub use cue::{Cue, KINDS, Subtitles, is_subtitle};
pub use draw::Picture;
pub use fonts::{Bytes, Fonts};
pub use packets::Packets;
pub use shape::Area;
pub use stage::{Screen, Shown, Stage};
