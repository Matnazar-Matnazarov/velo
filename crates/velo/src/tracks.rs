//! The subtitle tracks of a video (files next to it and tracks inside it),
//! which one is shown, and how tracks are called on screen.

use std::borrow::Cow;
use std::path::Path;
use std::sync::mpsc::Receiver;

use velo_core::{Micros, StreamInfo};

use crate::lang::{fill, t};
use crate::subs::{Cue, Subtitles};

/// `Ruscha dublyaj (rus)`, `rus` or `Trek 2`.
pub fn name(s: &StreamInfo, i: usize) -> String {
    match (&s.title, &s.language) {
        (Some(t), Some(l)) if !t.is_empty() => format!("{t} ({l})"),
        (Some(t), None) if !t.is_empty() => t.clone(),
        (_, Some(l)) => l.clone(),
        _ => fill(t().track, &[&(i + 1)]),
    }
}

/// Fits a button: the language, or the number of the track.
pub fn short_name(s: &StreamInfo, i: usize) -> String {
    match &s.language {
        Some(l) if l != "und" => format!("{} {l}", i + 1),
        _ => format!("{}", i + 1),
    }
}

struct Track {
    subs: Subtitles,
    short: String,
    /// Set for tracks inside the video: the stream their cues come from.
    stream: Option<usize>,
}

#[derive(Default)]
pub struct SubTracks {
    tracks: Vec<Track>,
    at: usize,
    off: bool,
    /// Added to the time of every cue; positive shows them later.
    pub delay: Micros,
}

impl SubTracks {
    /// Finds the subtitles of a newly opened video. Files come first: someone
    /// put them there on purpose. On/off carries over from the last video.
    pub fn open(&mut self, video: &Path, streams: &[StreamInfo]) {
        self.tracks.clear();
        self.delay = 0;
        for path in Subtitles::find_for(video) {
            self.load_quietly(&path);
        }
        let files = self.tracks.len();
        for (i, s) in streams.iter().enumerate() {
            self.tracks.push(Track { subs: Subtitles::named(name(s, i)), short: short_name(s, i), stream: Some(s.index) });
        }
        // Without files, the track the video marks as its default.
        self.at = if files > 0 { 0 } else { streams.iter().position(|s| s.default).unwrap_or(0) };
    }

    fn load_quietly(&mut self, path: &Path) -> Option<usize> {
        let subs = Subtitles::load(path)?;
        log::info!("subtitles: {} ({} cues)", subs.name, subs.len());
        let short = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
        self.tracks.push(Track { subs, short, stream: None });
        Some(self.tracks.len() - 1)
    }

    /// Adds a file the user picked and shows it. Returns its name.
    pub fn load(&mut self, path: &Path) -> Option<String> {
        self.at = self.load_quietly(path)?;
        self.off = false;
        Some(self.tracks[self.at].subs.name.clone())
    }

    /// Takes cues the demuxer has come across.
    pub fn collect(&mut self, cues: &Receiver<(usize, Cue)>) {
        for (stream, cue) in cues.try_iter() {
            if let Some(t) = self.tracks.iter_mut().find(|t| t.stream == Some(stream)) {
                t.subs.add(cue);
            }
        }
    }

    pub fn names(&self) -> impl Iterator<Item = String> + '_ {
        self.tracks.iter().map(|t| t.short.clone())
    }

    pub fn full_names(&self) -> impl Iterator<Item = &str> + '_ {
        self.tracks.iter().map(|t| t.subs.name.as_str())
    }

    pub fn selected(&self) -> Option<usize> {
        (!self.off && self.at < self.tracks.len()).then_some(self.at)
    }

    pub fn select(&mut self, i: Option<usize>) {
        self.off = i.is_none();
        if let Some(i) = i.filter(|&i| i < self.tracks.len()) {
            self.at = i;
        }
    }

    fn describe(&self) -> String {
        match self.selected() {
            Some(i) => fill(t().subtitle, &[&self.tracks[i].subs.name]),
            None if self.tracks.is_empty() => t().subtitle_none.into(),
            None => t().subtitle_off.into(),
        }
    }

    pub fn toggle(&mut self) -> String {
        if !self.tracks.is_empty() {
            self.off = !self.off;
        }
        self.describe()
    }

    /// Goes to the next track, then off, then to the first again.
    pub fn cycle(&mut self) -> String {
        match self.selected() {
            Some(i) if i + 1 < self.tracks.len() => self.select(Some(i + 1)),
            Some(_) => self.select(None),
            None if !self.tracks.is_empty() => self.select(Some(0)),
            None => {}
        }
        self.describe()
    }

    /// Text to show at media time `t`.
    pub fn at(&self, t: Micros) -> Option<Cow<'_, str>> {
        self.tracks[self.selected()?].subs.at(t - self.delay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_core::{Codec, Extradata, StreamKind};

    fn stream(index: usize, language: &str, default: bool) -> StreamInfo {
        StreamInfo {
            index,
            kind: StreamKind::Subtitle,
            codec: Codec::SubRip,
            extradata: Extradata::None,
            width: 0,
            height: 0,
            sample_rate: 0,
            channels: 0,
            language: Some(language.into()),
            title: None,
            default,
            rotation: 0,
            pixel_aspect: 1.0,
            codes: Default::default(),
            interlacing: None,
        }
    }

    #[test]
    fn tracks_inside_a_video() {
        let mut s = SubTracks::default();
        s.open(Path::new("/nowhere/film.mkv"), &[stream(3, "rus", false), stream(4, "uzb", true)]);
        assert_eq!(s.selected(), Some(1));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send((3, Cue { start: 0, end: 100, text: "ru".into() })).unwrap();
        tx.send((4, Cue { start: 0, end: 100, text: "uz".into() })).unwrap();
        tx.send((9, Cue { start: 0, end: 100, text: "?".into() })).unwrap();
        s.collect(&rx);
        assert_eq!(s.at(50).as_deref(), Some("uz"));
        s.delay = 80;
        assert_eq!((s.at(50).as_deref(), s.at(150).as_deref()), (None, Some("uz")));
        s.delay = 0;
        // uzb, off, rus, uzb
        assert_eq!(s.cycle(), "Subtitr o\u{2018}chirildi");
        assert_eq!(s.at(50).as_deref(), None);
        s.cycle();
        assert_eq!(s.at(50).as_deref(), Some("ru"));
        s.toggle();
        assert_eq!(s.selected(), None);
        s.toggle();
        assert_eq!(s.at(50).as_deref(), Some("ru"));
    }

    #[test]
    fn a_video_without_subtitles() {
        let mut s = SubTracks::default();
        s.open(Path::new("/nowhere/film.mkv"), &[]);
        assert_eq!((s.toggle(), s.cycle()), ("Subtitr yo\u{2018}q".into(), "Subtitr yo\u{2018}q".into()));
        assert_eq!(s.at(0).as_deref(), None);
    }
}
