//! The subtitle tracks of a video (files next to it and tracks inside it),
//! which one is shown, and how tracks are called on screen.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use velo_core::{Codec, Extradata, Micros, StreamInfo};
use velo_subs::{Bytes, Cue, Fonts, Screen, Shown, Stage, Subtitles};

use crate::lang::{fill, t};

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

pub struct SubTracks {
    tracks: Vec<Track>,
    at: usize,
    off: bool,
    /// Added to the time of every cue; positive shows them later.
    pub delay: Micros,
    stage: Stage,
    fonts: Fonts,
}

impl SubTracks {
    /// `fonts` are the folders of the system with fonts in them.
    pub fn new(fonts: Vec<PathBuf>) -> Self {
        let fonts = Fonts::new(velo_render::ui::FONT, fonts);
        Self { tracks: Vec::new(), at: 0, off: false, delay: 0, stage: Stage::default(), fonts }
    }

    /// Finds the subtitles of a newly opened video. Files come first: someone
    /// put them there on purpose. On/off carries over from the last video.
    /// `fonts` are places in the video.
    pub fn open(&mut self, video: &Path, streams: &[StreamInfo], fonts: &[(u64, u64)]) {
        let inside: Vec<Bytes> = fonts.iter().map(|&(at, len)| Bytes::of(video, at, len)).collect();
        self.fonts.attach(&inside);
        self.tracks.clear();
        self.delay = 0;
        for path in Subtitles::find_for(video) {
            self.load_quietly(&path);
        }
        let files = self.tracks.len();
        for (i, s) in streams.iter().enumerate() {
            let header = match &s.extradata {
                Extradata::Raw(h) if s.codec == Codec::Ass => Some(h.as_slice()),
                _ => None,
            };
            let name = name(s, i);
            let subs = if s.codec.is_pictures() { Subtitles::pictures(name) } else { Subtitles::named(name, header) };
            subs.prepare(&self.fonts);
            self.tracks.push(Track { subs, short: short_name(s, i), stream: Some(s.index) });
        }
        // Without files, the track the video marks as its default.
        self.at = if files > 0 { 0 } else { streams.iter().position(|s| s.default).unwrap_or(0) };
    }

    /// Adds the tracks of a file, and says which is the first of them.
    fn load_quietly(&mut self, path: &Path) -> Option<usize> {
        let first = self.tracks.len();
        for subs in Subtitles::load(path) {
            subs.prepare(&self.fonts);
            log::info!("subtitles: {} ({} cues)", subs.name, subs.count());
            let short = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
            self.tracks.push(Track { subs, short, stream: None });
        }
        (first < self.tracks.len()).then_some(first)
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
                cue.prepare(&self.fonts);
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

    /// The fonts of the open video, which came later than the rest.
    pub fn attach(&mut self, fonts: Vec<Arc<[u8]>>) {
        self.fonts.attach(&fonts.into_iter().map(Bytes::held).collect::<Vec<_>>());
        self.stage = Stage::default();
    }

    /// Has what is needed at media time `t` read from files that are too large
    /// to keep.
    pub fn come_to(&mut self, t: Micros) {
        if let Some(i) = self.selected() {
            self.tracks[i].subs.come_to(t - self.delay);
        }
    }

    /// Whether there is anything to show at media time `t`.
    pub fn any(&self, t: Micros) -> bool {
        self.selected().is_some_and(|i| self.tracks[i].subs.any(t - self.delay))
    }

    /// The pictures to show at media time `t`. `lift` pixels at the bottom are
    /// to stay free.
    pub fn show(&mut self, t: Micros, screen: &Screen, lift: f32) -> Vec<Shown<'_>> {
        match self.selected() {
            Some(i) => self.stage.show(&self.tracks[i].subs, t - self.delay, screen, lift, &mut self.fonts),
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use velo_core::StreamKind;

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

    /// What is said at `t`.
    fn said(s: &SubTracks, t: Micros) -> Option<String> {
        s.tracks[s.selected()?].subs.words(t - s.delay)
    }

    #[test]
    fn tracks_inside_a_video() {
        let mut s = SubTracks::new(Vec::new());
        s.open(Path::new("/nowhere/film.mkv"), &[stream(3, "rus", false), stream(4, "uzb", true)], &[]);
        assert_eq!(s.selected(), Some(1));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send((3, Cue::plain(0, 100, "ru").unwrap())).unwrap();
        tx.send((4, Cue::plain(0, 100, "uz").unwrap())).unwrap();
        tx.send((9, Cue::plain(0, 100, "?").unwrap())).unwrap();
        s.collect(&rx);
        assert_eq!(said(&s, 50).as_deref(), Some("uz"));
        s.delay = 80;
        assert_eq!((said(&s, 50).as_deref(), said(&s, 150).as_deref()), (None, Some("uz")));
        s.delay = 0;
        // uzb, off, rus, uzb
        assert_eq!(s.cycle(), "Subtitr o\u{2018}chirildi");
        assert_eq!(said(&s, 50).as_deref(), None);
        s.cycle();
        assert_eq!(said(&s, 50).as_deref(), Some("ru"));
        s.toggle();
        assert_eq!(s.selected(), None);
        s.toggle();
        assert_eq!(said(&s, 50).as_deref(), Some("ru"));
    }

    #[test]
    fn a_video_without_subtitles() {
        let mut s = SubTracks::new(Vec::new());
        s.open(Path::new("/nowhere/film.mkv"), &[], &[]);
        assert_eq!((s.toggle(), s.cycle()), ("Subtitr yo\u{2018}q".into(), "Subtitr yo\u{2018}q".into()));
        assert_eq!(said(&s, 0).as_deref(), None);
    }
}
