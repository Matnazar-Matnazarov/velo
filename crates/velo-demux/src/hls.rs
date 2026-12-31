//! Films and broadcasts in pieces (HTTP Live Streaming). The pieces are files
//! of other containers; here they are put together to one video, with sound
//! that may come on its own, and with times that go on where pieces of another
//! origin follow, such as advertisements.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use velo_core::{Demuxer, Error, Extradata, Micros, Packet, Result, StreamInfo, StreamKind};
use velo_net::{Chain, Feed, List, Master, Playlist, Sound, Stream, Variant};

use crate::packed::{PackedDemuxer, is_packed};
use crate::source::{Net, client};
use crate::{Mp4Demuxer, Source, TsDemuxer, mend};

/// Playlists are text.
const LONGEST: usize = 16 << 20;
/// Timestamps that are further off than this from where the list says a piece
/// is are no guide to it.
const FAR: Micros = 10_000_000;
/// Times of transport streams start over after this.
const WRAP: Micros = (1i64 << 33) * 100 / 9;

/// Lines on the largest screen: more of them in a picture are of no use.
static SCREEN: AtomicU32 = AtomicU32::new(1080);

pub fn set_screen(lines: u32) {
    SCREEN.store(lines.max(480), Ordering::Relaxed);
}

/// What the pieces are.
enum Inner {
    Ts(TsDemuxer),
    Mp4(Box<Mp4Demuxer>),
    Packed(PackedDemuxer),
}

impl Inner {
    fn open(chain: &Arc<Chain>) -> Result<Self> {
        let source = Source::Chain(chain.clone());
        let mut head = [0; 204 * 9];
        let n = source.read_at(&mut head, 0)?;
        let head = &head[..n];
        let inner = if crate::is_mp4(head) {
            Inner::Mp4(Box::new(Mp4Demuxer::open(source)?))
        } else if crate::ts::layout(head).is_some() {
            Inner::Ts(TsDemuxer::open(source)?)
        } else if is_packed(head) {
            Inner::Packed(PackedDemuxer::open(source)?)
        } else {
            return Err(Error::Unsupported("pieces of an unknown kind".into()));
        };
        chain.settle();
        Ok(inner)
    }

    fn demux(&mut self) -> &mut dyn Demuxer {
        match self {
            Inner::Ts(d) => d,
            Inner::Mp4(d) => &mut **d,
            Inner::Packed(d) => d,
        }
    }

    /// The first time in it, as the pieces have it, and what has to be added
    /// to the times of its packets to get those.
    fn times(&self) -> (Micros, Micros) {
        match self {
            // Its packets count from the first one.
            Inner::Ts(d) => (d.base(), d.base()),
            Inner::Mp4(d) => (d.first().unwrap_or(0), 0),
            Inner::Packed(d) => (d.first, 0),
        }
    }

    fn wraps(&self) -> bool {
        !matches!(self, Inner::Mp4(_))
    }
}

/// One of the playlists that are played together.
struct Side {
    feed: Feed,
    inner: Option<Inner>,
    /// Which of our streams those of `inner` are.
    map: Vec<Option<usize>>,
    /// Added to the times of `inner`.
    shift: Micros,
    /// There were pictures of another kind than those that the decoder was
    /// opened with. Nobody knows from then on which parameter sets it has.
    mixed: bool,
    /// Goes in front of every keyframe since then.
    sets: Vec<u8>,
    next: Option<Packet>,
    ended: bool,
}

pub struct HlsDemuxer {
    sides: Vec<Side>,
    streams: Vec<StreamInfo>,
    duration: Option<Micros>,
    /// From the times in the pieces to those of the video, for each era.
    shifts: HashMap<u64, Micros>,
    /// The time of the last packet of each stream.
    last: Vec<Option<Micros>>,
    /// Where it was gone to: pieces of sound may begin before those of pictures.
    from: Micros,
    /// Where to go, if everything up to there is loaded.
    near: Option<Micros>,
    /// What was read to find the last keyframe before that.
    found: VecDeque<Packet>,
}

fn micros(seconds: f64) -> Micros {
    (seconds * 1e6).round() as Micros
}

fn has(v: &Variant, names: &[&str]) -> bool {
    v.codecs.split(',').any(|c| names.iter().any(|n| c.trim().starts_with(n)))
}

/// Of all variants those that can take each other's place: with pictures of
/// one kind that every computer can decode if there is such a one, and that fit
/// the screen; with sound of one kind.
fn choose(m: Master) -> (Vec<Variant>, Option<Sound>) {
    const PICTURES: [&[&str]; 3] = [&["avc1", "avc3"], &["hvc1", "hev1"], &["vp09", "av01"]];
    const SOUNDS: [&[&str]; 3] = [&["mp4a"], &["ac-3", "ec-3"], &["opus", "flac"]];
    let mut all = m.variants;
    if all.iter().any(|v| v.height > 0 || PICTURES.iter().any(|p| has(v, p))) {
        // Sound alone, for the worst of networks.
        all.retain(|v| v.height > 0 || v.codecs.is_empty() || PICTURES.iter().any(|p| has(v, p)));
    }
    for kinds in [PICTURES, SOUNDS] {
        if let Some(kind) = kinds.iter().find(|k| all.iter().any(|v| has(v, k))) {
            all.retain(|v| has(v, kind) || v.codecs.is_empty());
        }
    }
    let screen = SCREEN.load(Ordering::Relaxed);
    let least = all.iter().map(|v| v.height).min().unwrap_or(0);
    all.retain(|v| v.height <= screen.max(least));
    // The same quality from a second server, or without its sound.
    all.sort_by_key(|v| v.bandwidth);
    all.dedup_by_key(|v| v.bandwidth);
    let group = all.last().and_then(|v| v.audio.clone());
    let mut sounds: Vec<Sound> = m.sounds.into_iter().filter(|s| Some(&s.group) == group.as_ref()).collect();
    sounds.sort_by_key(|s| !s.default);
    (all, sounds.into_iter().next().filter(|s| s.url.is_some()))
}

/// The sets of a record as they are in a packet, each with its length.
fn sets_of(e: &Extradata) -> Vec<u8> {
    let sets = match e {
        Extradata::Avcc(r) => mend::sets(r, false),
        Extradata::Hvcc(r) => mend::sets(r, true),
        _ => Vec::new(),
    };
    sets.iter().flat_map(|s| (s.len() as u32).to_be_bytes().into_iter().chain(s.iter().copied())).collect()
}

impl HlsDemuxer {
    /// `playlist` is where the playlist comes from.
    pub fn open(playlist: &Stream) -> Result<(Self, Net)> {
        let mut text = Vec::new();
        while text.len() < LONGEST {
            let old = text.len();
            text.resize(old + (64 << 10), 0);
            let n = playlist.read_at(&mut text[old..], old as u64)?;
            text.truncate(old + n);
            if n < 64 << 10 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&text);
        let (variants, sound, list) = match Playlist::parse(&text, &playlist.url()).map_err(Error::Unsupported)? {
            Playlist::Media(list) => {
                let url = playlist.address();
                (vec![Variant { url, bandwidth: 0, height: 0, codecs: String::new(), audio: None }], None, Some(list))
            }
            Playlist::Master(m) => {
                let (variants, sound) = choose(m);
                (variants, sound, None)
            }
        };
        Self::with(variants, sound, list)
    }

    fn with(variants: Vec<Variant>, sound: Option<Sound>, list: Option<List>) -> Result<(Self, Net)> {
        let mut feeds = vec![Feed::open(client(), variants, list)?];
        if let Some(Sound { url: Some(url), .. }) = &sound {
            let only = Variant { url: url.clone(), bandwidth: 0, height: 0, codecs: String::new(), audio: None };
            feeds.push(Feed::open(client(), vec![only], None)?);
        }
        feeds.iter().for_each(|f| f.go(0.0));
        let side = |f: &Feed| Side {
            feed: f.clone(),
            inner: None,
            map: Vec::new(),
            shift: 0,
            mixed: false,
            sets: Vec::new(),
            next: None,
            ended: false,
        };
        let mut d = Self {
            duration: feeds[0].seconds().map(micros),
            sides: feeds.iter().map(side).collect(),
            streams: Vec::new(),
            shifts: HashMap::new(),
            last: Vec::new(),
            from: Micros::MIN,
            near: None,
            found: VecDeque::new(),
        };
        for i in 0..d.sides.len() {
            if !d.open_next(i)? {
                return Err(Error::Malformed("a playlist without pieces".into()));
            }
            let inner = d.sides[i].inner.as_mut().map_or(&[][..], |n| n.demux().streams());
            let mut map = Vec::new();
            for s in inner {
                // Sound that comes on its own is the one to listen to.
                let wanted = i > 0 || sound.is_none() || s.kind != StreamKind::Audio;
                map.push(wanted.then_some(d.streams.len()));
                if wanted {
                    let mut s = s.clone();
                    s.index = d.streams.len();
                    if let Some(from) = sound.as_ref().filter(|_| i > 0) {
                        s.language = s.language.or(from.language.clone());
                        s.title = Some(from.name.clone()).filter(|n| !n.is_empty());
                    }
                    d.streams.push(s);
                }
            }
            d.sides[i].map = map;
        }
        d.last = vec![None; d.streams.len()];
        Ok((d, Net::Pieces(feeds)))
    }

    /// Opens the next run of pieces of a side. `false` if there is none.
    fn open_next(&mut self, i: usize) -> Result<bool> {
        let side = &mut self.sides[i];
        let Some(n) = side.feed.next()? else { return Ok(false) };
        let mut inner = Inner::open(&Arc::new(n.chain))?;
        let (first, own) = inner.times();
        let start = micros(n.start);
        let mut shift = *self.shifts.entry(n.era).or_insert(start - first);
        if inner.wraps() {
            shift -= ((first + shift - start) as f64 / WRAP as f64).round() as Micros * WRAP;
        }
        if (first + shift - start).abs() > FAR {
            log::debug!("timestamps that start anew at {start}");
            shift = start - first;
            self.shifts.insert(n.era, shift);
        }
        side.shift = shift + own;
        side.sets.clear();
        // The first one tells what there is; others are to have the same.
        if !side.map.is_empty() {
            let ours: Vec<usize> = side.map.iter().flatten().copied().collect();
            let mut taken = Vec::new();
            side.map = Vec::new();
            for s in inner.demux().streams() {
                let same = |&&o: &&usize| {
                    self.streams[o].kind == s.kind && self.streams[o].codec == s.codec && !taken.contains(&o)
                };
                let o = ours.iter().find(same).copied();
                taken.extend(o);
                side.map.push(o);
                if let Some(o) = o.filter(|_| s.kind == StreamKind::Video) {
                    side.mixed |= s.extradata != self.streams[o].extradata;
                    if side.mixed {
                        side.sets = sets_of(&s.extradata);
                    }
                }
            }
        }
        side.inner = Some(inner);
        Ok(true)
    }

    /// Goes on with what is sent now, after a broadcast has run away.
    fn rejoin(&mut self) {
        let at = self.last.iter().flatten().max().copied().unwrap_or(0);
        log::info!("the broadcast has gone on; joining it again");
        self.go(at);
    }

    fn go(&mut self, to: Micros) {
        if self.duration.is_none() {
            self.shifts.clear();
        }
        for s in &mut self.sides {
            (s.inner, s.next, s.ended) = (None, None, false);
            s.feed.go(to as f64 / 1e6);
        }
        (self.from, self.near) = (to, None);
        self.found.clear();
    }

    /// Has a packet of side `i` ready, unless it has ended.
    fn fill(&mut self, i: usize) -> Result<()> {
        while self.sides[i].next.is_none() && !self.sides[i].ended {
            let side = &mut self.sides[i];
            let Some(inner) = &mut side.inner else {
                if !self.open_next(i)? {
                    if self.sides[i].feed.has_lapsed() {
                        self.rejoin();
                    } else {
                        self.sides[i].ended = true;
                    }
                }
                continue;
            };
            let Some(mut p) = inner.demux().read_packet()? else {
                side.inner = None;
                continue;
            };
            let Some(stream) = side.map.get(p.stream).copied().flatten() else { continue };
            (p.stream, p.pts, p.dts) = (stream, p.pts + side.shift, p.dts + side.shift);
            if self.streams[stream].kind == StreamKind::Audio {
                // Some of it comes again in another quality.
                if self.last[stream].is_some_and(|l| p.pts <= l) || p.pts + p.duration <= self.from {
                    continue;
                }
            } else if p.keyframe && !side.sets.is_empty() {
                p.data.splice(..0, side.sets.iter().copied());
            }
            self.last[stream] = Some(p.pts);
            side.next = Some(p);
        }
        Ok(())
    }

    /// The earliest packet of all sides.
    fn first(&mut self) -> Result<Option<Packet>> {
        for i in 0..self.sides.len() {
            self.fill(i)?;
        }
        let first = self.sides.iter_mut().filter(|s| s.next.is_some());
        Ok(first.min_by_key(|s| s.next.as_ref().map(|p| p.dts)).and_then(|s| s.next.take()))
    }

    /// Reads up to `to`, and keeps what comes from its last keyframe on.
    fn find(&mut self, to: Micros) -> Result<()> {
        while let Some(p) = self.first()? {
            let is_video = self.streams[p.stream].kind == StreamKind::Video;
            if is_video && p.keyframe && p.pts <= to {
                self.found.retain(|f| self.streams[f.stream].kind != StreamKind::Video);
                self.from = p.pts;
            }
            let is_behind = p.dts > to;
            self.found.push_back(p);
            if is_video && is_behind {
                break;
            }
        }
        // Sound from before that keyframe may be behind it in the file.
        let from = self.from;
        self.found.retain(|f| self.streams[f.stream].kind == StreamKind::Video || f.pts + f.duration > from);
        Ok(())
    }
}

impl Demuxer for HlsDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn duration(&self) -> Option<Micros> {
        self.duration
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(to) = self.near.take() {
            self.find(to)?;
        }
        match self.found.pop_front() {
            Some(p) => Ok(Some(p)),
            None => self.first(),
        }
    }

    fn seek(&mut self, to: Micros) -> Result<Micros> {
        let Some(end) = self.duration else {
            return Err(Error::Unsupported("seeking in a broadcast".into()));
        };
        let to = to.clamp(0, (end - 1).max(0));
        let starts = self.sides[0].feed.starts();
        let i = starts.partition_point(|s| micros(*s) <= to).saturating_sub(1);
        // All of them from where the pictures begin.
        let start = starts.get(i).map_or(0, |s| micros(*s));
        self.last.fill(None);
        self.go(start);
        // Pieces may have several keyframes. To look for the last one takes no
        // time if all of it is here; else decoding begins while it is loaded.
        let is_here = |s: &Side| s.feed.state().ahead > (to - start) as f64 / 1e6;
        if self.streams.iter().any(|s| s.kind == StreamKind::Video) && self.sides.iter().all(is_here) {
            self.near = Some(to);
        }
        Ok(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant(bandwidth: u64, height: u32, codecs: &str) -> Variant {
        let url = velo_net::Url::parse("http://a/b").unwrap();
        Variant { url, bandwidth, height, codecs: codecs.into(), audio: Some("s".into()) }
    }

    fn chosen(v: &[(u64, u32, &str)]) -> Vec<u64> {
        let variants = v.iter().map(|&(b, h, c)| variant(b, h, c)).collect();
        choose(Master { variants, sounds: Vec::new() }).0.iter().map(|v| v.bandwidth).collect()
    }

    #[test]
    fn qualities_that_can_follow_each_other() {
        // HEVC and Dolby are left to those who have nothing else.
        let all = [
            (3, 720, "avc1.64001f,mp4a.40.2"),
            (1, 360, "avc1.42e01e,mp4a.40.2"),
            (9, 1080, "hvc1.1.6.L120.90,mp4a.40.2"),
            (5, 1080, "avc1.640028,ec-3"),
            (0, 0, "mp4a.40.2"),
            (20, 2160, "avc1.640033,mp4a.40.2"),
        ];
        assert_eq!(chosen(&all), [1, 3]);
        assert_eq!(chosen(&[(9, 1080, "hvc1.1"), (4, 720, "hev1.1"), (3, 0, "mp4a.40.2")]), [4, 9]);
        assert_eq!(chosen(&[(3, 0, ""), (2, 0, "")]), [2, 3]);
        assert_eq!(chosen(&[(3, 0, "mp4a.40.2")]), [3]);
        // Larger than the screen is still better than nothing.
        assert_eq!(chosen(&[(30, 2160, "avc1"), (40, 4320, "avc1")]), [30]);
    }

    #[test]
    fn sound_of_its_own() {
        let sound = |group: &str, name: &str, default, url: Option<&str>| Sound {
            group: group.into(),
            name: name.into(),
            language: None,
            default,
            url: url.and_then(velo_net::Url::parse),
        };
        let url = Some("http://a/s.m3u8");
        let pick = |sounds: Vec<Sound>| choose(Master { variants: vec![variant(1, 0, "")], sounds }).1.map(|s| s.name);
        assert_eq!(
            pick(vec![sound("s", "a", false, url), sound("s", "b", true, url), sound("t", "c", true, url)]).as_deref(),
            Some("b")
        );
        // It is with the pictures already.
        assert_eq!(pick(vec![sound("s", "a", true, None), sound("s", "b", false, url)]), None);
    }
}
