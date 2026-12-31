//! Subtitles: reading them, and drawing them as pictures that lie over the
//! video.

mod cue;
mod draw;
mod fonts;
mod shape;
mod stage;
mod style;

pub use cue::{Cue, Subtitles, cue_from_packet, is_subtitle};
pub use draw::Picture;
pub use fonts::{Bytes, Fonts};
pub use shape::Area;
pub use stage::{Screen, Shown, Stage};
