//! Cues from the packets of a video file.

use velo_core::{Codec, Extradata, Micros, Packet};

use crate::cue::{Cue, cue_from_packet};
use crate::dvb::Dvb;
use crate::dvd::Dvd;
use crate::pgs::{Page, Pgs};

/// How long a picture is on when nothing says that it goes, and at most: no one
/// looks at one for longer.
const LONG: Micros = 60_000_000;

enum Kind {
    Text(Codec),
    Pgs(Pgs),
    Dvd(Dvd),
    Dvb(Dvb),
}

/// Reads one track of subtitles.
pub struct Packets {
    kind: Kind,
    /// What is on the screen until something else comes.
    open: Vec<Cue>,
}

impl Packets {
    /// For a track that is packed like this, with what the file says about it.
    pub fn new(codec: Codec, about: &Extradata) -> Self {
        let about = match about {
            Extradata::Raw(b) => b.as_slice(),
            _ => &[],
        };
        let kind = match codec {
            Codec::Pgs => Kind::Pgs(Pgs::default()),
            Codec::VobSub => Kind::Dvd(Dvd::parse(&String::from_utf8_lossy(about))),
            Codec::DvbSub => Kind::Dvb(Dvb::new(about)),
            text => Kind::Text(text),
        };
        Self { kind, open: Vec::new() }
    }

    pub fn read(&mut self, p: &Packet) -> Vec<Cue> {
        let pages = match &mut self.kind {
            Kind::Text(codec) => return cue_from_packet(*codec, p).into_iter().collect(),
            Kind::Pgs(pgs) => pgs.read(&p.data, p.pts),
            Kind::Dvd(dvd) => dvd.read(&p.data, p.pts).into_iter().collect(),
            Kind::Dvb(dvb) => dvb.read(&p.data, p.pts),
        };
        let mut cues = Vec::new();
        for page in pages {
            let long = page.long.or(Some(p.duration).filter(|d| *d > 0));
            let shown = of(page, long);
            self.open = if long.is_none() { shown.clone() } else { Vec::new() };
            cues.extend(shown);
        }
        cues
    }

    /// Reading goes on somewhere else, and has come to `at` here: what is on
    /// may have been about to go.
    pub fn leave(&mut self, at: Micros) -> Vec<Cue> {
        if let Kind::Pgs(p) = &mut self.kind {
            *p = Pgs::default();
        }
        let mut open = std::mem::take(&mut self.open);
        open.iter_mut().for_each(|c| c.end = at.clamp(c.start, c.end));
        open
    }
}

fn of(page: Page, long: Option<Micros>) -> Vec<Cue> {
    if page.images.is_empty() {
        return vec![Cue::nothing(page.start)];
    }
    let end = page.start + long.unwrap_or(LONG).min(LONG);
    page.images.into_iter().map(|i| Cue::image(page.start, end, i)).collect()
}
