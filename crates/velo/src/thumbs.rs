//! Pictures of videos besides the one playing: a cover for every video in the
//! playlist, the frames of an A-B range, and the short silent preview that
//! plays while the pointer rests on a video.
//!
//! Two threads do the work, one for the still pictures and one for the
//! preview, so a preview starts at once however many covers are missing. They
//! are started when first needed and sleep when there is nothing to do.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use velo_core::{Demuxer, Micros, StreamInfo, StreamKind, VideoDecoder, VideoFrame};
use velo_render::ui::{PREVIEW_MAX, TILE, TILES, crop};
use velo_video::Mode;
use winit::event_loop::EventLoopProxy;

use crate::app::Wake;
use crate::scale;

/// Before every picture there is.
const ANY: Micros = Micros::MIN / 2;
/// A picture this much before the time asked for is the right one.
const SLACK: Micros = 15_000;
/// Time an exact frame may take before a nearby one is used instead.
const EXACT_FOR: Duration = Duration::from_millis(500);
/// The same for a picture that follows the pointer.
const QUICK_FOR: Duration = Duration::from_millis(120);
/// How long a decoder is kept ready for the next picture of the same video.
const LINGER: Duration = Duration::from_secs(3);
/// Longest wait for any picture at all.
const PATIENCE: Duration = Duration::from_secs(2);
/// Where covers are taken from, in percent of the length: the first of these
/// that is not dark (many videos open on black).
const COVER_AT: [Micros; 3] = [10, 35, 60];
const DARK: u32 = 28;
/// The pointer has to stay on a video this long before its preview starts.
const SETTLE: Duration = Duration::from_millis(120);
/// A preview stops after this long, in case the pointer was just left there.
const PREVIEW_FOR: Duration = Duration::from_secs(60);
/// Previews of longer videos are made of short clips from all over them.
const CLIP: Micros = 2_000_000;
const CLIPS_AT: [Micros; 4] = [10, 35, 60, 85];

/// What a still picture shows.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Cover(PathBuf),
    Frame(PathBuf, Micros),
    /// The picture at about this time, all of it, squeezed into the tile.
    /// Made quickly: a keyframe nearby will do.
    Peek(PathBuf, Micros),
}

impl Key {
    pub fn video(&self) -> &Path {
        match self {
            Key::Cover(v) | Key::Frame(v, _) | Key::Peek(v, _) => v,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Facts {
    pub duration: Option<Micros>,
    /// Picture size as shown.
    pub size: (u32, u32),
}

/// Something one of the threads has finished.
pub enum Made {
    /// `rgba` (of size [`TILE`]) is missing when the video cannot be shown.
    Tile { key: Key, rgba: Option<Vec<u8>>, facts: Option<Facts> },
    Preview { path: PathBuf, size: (u32, u32), rgba: Vec<u8> },
}

/// Which tile of the picture atlas holds what; the longest unused one makes
/// room for a new picture.
#[derive(Default)]
pub struct Shelf {
    tiles: HashMap<Key, (usize, u64)>,
    now: u64,
    failed: HashSet<Key>,
    facts: HashMap<PathBuf, Facts>,
}

impl Shelf {
    pub fn get(&mut self, key: &Key) -> Option<usize> {
        self.now += 1;
        let t = self.tiles.get_mut(key)?;
        t.1 = self.now;
        Some(t.0)
    }

    /// The picture of `video` made for a time closest to `t`, not further
    /// from it than `within`.
    pub fn nearest(&mut self, video: &Path, t: Micros, within: Micros) -> Option<usize> {
        let away = |k: &Key| match k {
            Key::Peek(p, at) if p == video => Some((at - t).abs()).filter(|&d| d <= within),
            _ => None,
        };
        let key = self.tiles.keys().filter_map(|k| Some((away(k)?, k))).min_by_key(|k| k.0)?.1.clone();
        self.get(&key)
    }

    /// The pictures are gone from the memory they were in.
    pub fn forget_pictures(&mut self) {
        self.tiles.clear();
    }

    pub fn failed(&self, key: &Key) -> bool {
        self.failed.contains(key)
    }

    pub fn missing(&self, key: &Key) -> bool {
        !self.tiles.contains_key(key) && !self.failed(key)
    }

    pub fn facts(&self, video: &Path) -> Option<Facts> {
        self.facts.get(video).copied()
    }

    /// Notes what has been made; returns the tile to put its picture in.
    pub fn put(&mut self, key: Key, made: bool, facts: Option<Facts>) -> Option<usize> {
        if let (Key::Cover(p), Some(f)) = (&key, facts) {
            self.facts.insert(p.clone(), f);
        }
        if !made {
            self.failed.insert(key);
            return None;
        }
        self.now += 1;
        let slot = match self.tiles.get(&key) {
            Some(t) => t.0,
            None if self.tiles.len() < TILES => self.tiles.len(),
            None => {
                let oldest = self.tiles.iter().min_by_key(|(_, t)| t.1).map(|(k, _)| k.clone())?;
                self.tiles.remove(&oldest)?.0
            }
        };
        self.tiles.insert(key, (slot, self.now));
        Some(slot)
    }
}

/// Hands work to a thread. Every new order has a new number, so the thread
/// can tell that what it is doing is no longer wanted.
struct Desk<T> {
    order: Mutex<(u64, T)>,
    changed: Condvar,
    stop: AtomicBool,
}

impl<T> Desk<T> {
    fn lock(&self) -> MutexGuard<'_, (u64, T)> {
        self.order.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, g: MutexGuard<'a, (u64, T)>) -> MutexGuard<'a, (u64, T)> {
        self.changed.wait(g).unwrap_or_else(PoisonError::into_inner)
    }

    /// As `wait`, but not longer than `d`; `false` if nothing changed.
    fn wait_for<'a>(&self, g: MutexGuard<'a, (u64, T)>, d: Duration) -> bool {
        let (_guard, r) = self.changed.wait_timeout(g, d).unwrap_or_else(PoisonError::into_inner);
        !r.timed_out()
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn current(&self, order: u64) -> bool {
        !self.stopped() && self.lock().0 == order
    }

    /// Sleeps until `until`; `false` as soon as `order` is out of date.
    fn rest(&self, order: u64, until: Instant) -> bool {
        let mut g = self.lock();
        loop {
            if self.stopped() || g.0 != order {
                return false;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            g = self.changed.wait_timeout(g, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

struct Worker<T> {
    desk: Arc<Desk<T>>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Default + Send + 'static> Worker<T> {
    fn start(name: &str, work: impl FnOnce(&Arc<Desk<T>>) + Send + 'static) -> Self {
        let desk = Arc::new(Desk { order: Mutex::default(), changed: Condvar::new(), stop: AtomicBool::new(false) });
        let own = desk.clone();
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || work(&own));
        if let Err(e) = &thread {
            log::warn!("{name}: {e}");
        }
        Self { desk, thread: thread.ok() }
    }

    fn order(&self, change: impl FnOnce(&mut T)) {
        let mut g = self.desk.lock();
        g.0 += 1;
        change(&mut g.1);
        drop(g);
        self.desk.changed.notify_all();
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        {
            // Under the lock, so the thread cannot miss it on its way to sleep.
            let _g = self.desk.lock();
            self.desk.stop.store(true, Ordering::Relaxed);
        }
        self.desk.changed.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Queue {
    wanted: Vec<Key>,
    /// Being made now.
    busy: Option<Key>,
}

/// The player's end of the two threads.
pub struct Thumbs {
    proxy: EventLoopProxy<Wake>,
    mode: Mode,
    stills: Option<Worker<Queue>>,
    preview: Option<Worker<Option<PathBuf>>>,
    asked: Vec<Key>,
    playing: Option<PathBuf>,
}

impl Thumbs {
    pub fn new(proxy: EventLoopProxy<Wake>, mode: Mode) -> Self {
        Self { proxy, mode, stills: None, preview: None, asked: Vec::new(), playing: None }
    }

    /// Makes these pictures, in this order, instead of those asked for before.
    pub fn want(&mut self, keys: Vec<Key>) {
        if keys == self.asked {
            return;
        }
        let (proxy, mode) = (self.proxy.clone(), self.mode);
        let w = self.stills.get_or_insert_with(|| {
            Worker::start("velo-thumbs", move |desk| make_stills(desk, mode, |m| drop(proxy.send_event(Wake::Made(m)))))
        });
        w.order(|q| q.wanted = keys.iter().filter(|&k| Some(k) != q.busy.as_ref()).cloned().collect());
        self.asked = keys;
    }

    /// Plays a preview of `video`, or stops. `true` if that is a change.
    pub fn play(&mut self, video: Option<&Path>) -> bool {
        if video == self.playing.as_deref() {
            return false;
        }
        self.playing = video.map(Path::to_path_buf);
        let (proxy, mode) = (self.proxy.clone(), self.mode);
        let w = self.preview.get_or_insert_with(|| {
            Worker::start("velo-preview", move |desk| make_previews(desk, mode, |m| drop(proxy.send_event(Wake::Made(m)))))
        });
        w.order(|p| p.clone_from(&self.playing));
        true
    }

    /// The video whose preview is wanted.
    pub fn playing(&self) -> Option<&Path> {
        self.playing.as_deref()
    }
}

fn make_stills(desk: &Arc<Desk<Queue>>, mode: Mode, done: impl Fn(Made)) {
    // Kept between the frames of one video, which are asked for in a row.
    let mut open: Option<(PathBuf, Reader)> = None;
    loop {
        let key = loop {
            let mut g = desk.lock();
            if desk.stopped() {
                return;
            }
            g.1.busy = None;
            if !g.1.wanted.is_empty() {
                let key = g.1.wanted.remove(0);
                g.1.busy = Some(key.clone());
                break key;
            }
            if open.is_some() {
                // Nothing to do for a while: free the decoder.
                if !desk.wait_for(g, LINGER) {
                    open = None;
                }
                continue;
            }
            drop(desk.wait(g));
        };
        let stop = desk.clone();
        let cancelled = move || stop.stopped();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &key {
            Key::Cover(p) => cover(p, mode, cancelled),
            Key::Frame(p, t) | Key::Peek(p, t) => {
                if open.as_ref().is_none_or(|o| o.0 != *p) {
                    drop(open.take());
                    open = Reader::open(p, mode, cancelled).map(|r| (p.clone(), r));
                }
                let r = open.as_mut().map(|o| &mut o.1);
                let made = r.and_then(|r| match &key {
                    Key::Peek(..) => r.picture_at(*t, QUICK_FOR).map(|f| r.whole(&f)),
                    _ => r.picture_at(*t, EXACT_FOR).map(|f| r.tile(&f)),
                });
                (made, None)
            }
        }));
        // A damaged file may crash a decoder; that one is not used again.
        let (rgba, facts) = r.unwrap_or_else(|_| {
            open = None;
            (None, None)
        });
        done(Made::Tile { key, rgba, facts });
    }
}

fn cover(path: &Path, mode: Mode, cancelled: impl Fn() -> bool + 'static) -> (Option<Vec<u8>>, Option<Facts>) {
    let Some(mut r) = Reader::open(path, mode, cancelled) else { return (None, None) };
    let (w, h) = r.video.display_size();
    let facts = Facts { duration: r.duration, size: (w.round() as u32, h.round() as u32) };
    let mut best: Option<(u32, Vec<u8>)> = None;
    for percent in COVER_AT {
        r.seek(r.duration.unwrap_or(0) / 100 * percent);
        let Some(f) = r.next(Instant::now() + PATIENCE) else { continue };
        let tile = r.tile(&f);
        let light = tile.chunks(4).map(|p| p[1] as u32).sum::<u32>() / (tile.len() as u32 / 4).max(1);
        if best.as_ref().is_none_or(|b| light > b.0) {
            best = Some((light, tile));
        }
        if light >= DARK {
            break;
        }
    }
    (best.map(|b| b.1), Some(facts))
}

fn make_previews(desk: &Arc<Desk<Option<PathBuf>>>, mode: Mode, show: impl Fn(Made)) {
    let mut seen = 0;
    loop {
        let path = {
            let mut g = desk.lock();
            loop {
                if desk.stopped() {
                    return;
                }
                if g.0 != seen {
                    seen = g.0;
                    if let Some(p) = &g.1 {
                        break p.clone();
                    }
                }
                g = desk.wait(g);
            }
        };
        if desk.rest(seen, Instant::now() + SETTLE) {
            let play = || play(&path, mode, desk, seen, &show);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(play)).is_err() {
                log::warn!("{}: the preview crashed", path.display());
            }
        }
    }
}

/// What a preview consists of: where clips start, and their length.
fn clips(duration: Option<Micros>) -> (Vec<Micros>, Micros) {
    match duration {
        Some(d) if d >= 2 * CLIP * CLIPS_AT.len() as Micros => (CLIPS_AT.iter().map(|p| d / 100 * p).collect(), CLIP),
        // Short: all of it.
        _ => (vec![0], 2 * CLIP * CLIPS_AT.len() as Micros),
    }
}

fn play(path: &Path, mode: Mode, desk: &Arc<Desk<Option<PathBuf>>>, order: u64, show: &impl Fn(Made)) {
    let watch = desk.clone();
    let Some(mut r) = Reader::open(path, mode, move || !watch.current(order)) else { return };
    let (starts, length) = clips(r.duration);
    let begun = Instant::now();
    while begun.elapsed() < PREVIEW_FOR {
        let mut last = ANY;
        for &start in &starts {
            // With keyframes far apart a clip may begin before the end of the
            // one before it: carry on from there instead of repeating.
            if r.keyframe_before(start).is_none_or(|k| k > last) {
                r.seek(start);
            }
            let mut first: Option<(Instant, Micros)> = None;
            let mut shown: Option<Instant> = None;
            while let Some(f) = r.next(Instant::now() + PATIENCE) {
                let (t0, from) = *first.get_or_insert((Instant::now(), f.pts));
                if f.pts - from >= length {
                    break;
                }
                let due = t0 + Duration::from_micros((f.pts - from).max(0) as u64);
                // A slow decoder gets time by showing fewer pictures.
                let late = Instant::now().saturating_duration_since(due) > Duration::from_millis(40);
                let gap = Duration::from_millis(if late { 200 } else { 25 });
                if shown.is_some_and(|t| due.max(Instant::now()) - t < gap) {
                    continue;
                }
                if !desk.rest(order, due) {
                    return;
                }
                let (size, rgba) = r.small(&f);
                show(Made::Preview { path: path.to_path_buf(), size, rgba });
                shown = Some(Instant::now());
                last = f.pts;
            }
        }
        if last == ANY {
            return; // Not one picture: trying again would only burn CPU.
        }
    }
}

/// Reads single pictures out of a video, without sound.
struct Reader {
    demux: Box<dyn Demuxer>,
    decoder: Box<dyn VideoDecoder>,
    video: StreamInfo,
    duration: Option<Micros>,
    keyframes: Vec<Micros>,
    mode: Mode,
    cancelled: Box<dyn Fn() -> bool>,
    /// Target of the last seek, and the time of the picture last returned.
    from: Micros,
    at: Option<Micros>,
    /// Pictures before this are only decoded as far as others need them.
    skip: Micros,
    ended: bool,
    failures: u32,
}

impl Reader {
    fn open(path: &Path, mode: Mode, cancelled: impl Fn() -> bool + 'static) -> Option<Self> {
        let open = || -> velo_core::Result<_> {
            let demux = velo_demux::open(path)?;
            let video = demux.streams().iter().find(|s| s.kind == StreamKind::Video).cloned();
            let video = video.ok_or_else(|| velo_core::Error::Unsupported("no video stream".into()))?;
            let decoder = velo_video::open_readable(&video, mode)?;
            Ok((demux, video, decoder))
        };
        let (demux, video, decoder) = open().inspect_err(|e| log::debug!("{}: {e}", path.display())).ok()?;
        Some(Self {
            duration: demux.duration(),
            keyframes: demux.keyframes(),
            demux,
            decoder,
            video,
            mode,
            cancelled: Box::new(cancelled),
            from: 0,
            at: None,
            skip: ANY,
            ended: false,
            failures: 0,
        })
    }

    fn seek(&mut self, to: Micros) {
        if let Err(e) = self.demux.seek(to) {
            log::debug!("thumbnail seek: {e}");
        }
        self.decoder.reset();
        (self.from, self.at, self.ended, self.failures) = (to, None, false, 0);
    }

    fn keyframe_before(&self, t: Micros) -> Option<Micros> {
        self.keyframes[..self.keyframes.partition_point(|&k| k <= t)].last().copied()
    }

    /// The next picture, unless the video or the time is over.
    fn next(&mut self, deadline: Instant) -> Option<VideoFrame> {
        loop {
            if let Some(f) = self.decoder.receive() {
                self.failures = 0;
                self.at = Some(f.pts);
                return Some(f);
            }
            if self.ended || Instant::now() > deadline || (self.cancelled)() {
                return None;
            }
            match self.demux.read_packet() {
                Ok(Some(p)) if p.stream == self.video.index => {
                    if p.pts < self.skip - 100_000 && self.decoder.disposable(&p) {
                        continue;
                    }
                    if let Err(e) = self.decoder.send(&p) {
                        log::debug!("thumbnail: {e}");
                        self.failures += 1;
                        if self.failures >= 3 && !self.use_cpu() {
                            self.ended = true;
                        }
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => {
                    self.decoder.drain();
                    self.ended = true;
                }
            }
        }
    }

    /// Starts over from the last seek on the CPU: the GPU cannot do this one.
    fn use_cpu(&mut self) -> bool {
        if self.mode != Mode::Auto {
            return false;
        }
        self.mode = Mode::Cpu;
        let Ok(d) = velo_video::open_readable(&self.video, Mode::Cpu) else { return false };
        self.decoder = d;
        self.seek(self.from);
        true
    }

    /// The picture shown at `t`, or one near it when that takes longer than
    /// `patience`. Asking for ever later times is quick.
    fn picture_at(&mut self, t: Micros, patience: Duration) -> Option<VideoFrame> {
        let on_the_way = self.at.is_some_and(|at| at < t && self.keyframe_before(t).is_some_and(|k| k <= at));
        self.skip = t;
        // Half a second early, so there is something to show when `t` is
        // after the last picture.
        self.decoder.skip_before(t - 500_000);
        if self.ended || !on_the_way {
            self.seek(t);
        }
        let deadline = Instant::now() + patience;
        let mut last = None;
        while let Some(f) = self.next(deadline) {
            if f.pts + SLACK >= t {
                return Some(f);
            }
            last = Some(f);
        }
        if last.is_some() || (self.cancelled)() {
            return last;
        }
        // Too far from a keyframe: the next picture will do. Or the video has
        // no pictures left at `t`: its last one.
        self.decoder.skip_before(ANY);
        let over = self.ended;
        if over {
            self.seek(t);
        }
        let deadline = Instant::now() + PATIENCE;
        while let Some(f) = self.next(deadline) {
            last = Some(f);
            if !over {
                break;
            }
        }
        last
    }

    fn quarters(&self) -> u8 {
        (self.video.rotation / 90) as u8
    }

    /// `f` cut to the shape of a tile.
    fn tile(&self, f: &VideoFrame) -> Vec<u8> {
        let size = scale::shown_size(f, self.quarters(), self.video.pixel_aspect);
        let (x, y, w, h) = crop(size, TILE.0 as f32 / TILE.1 as f32);
        scale::rgba(f, self.quarters(), [x / size.0, y / size.1, w / size.0, h / size.1], TILE, 4)
    }

    /// All of `f` in a tile, whatever its shape.
    fn whole(&self, f: &VideoFrame) -> Vec<u8> {
        scale::rgba(f, self.quarters(), [0.0, 0.0, 1.0, 1.0], TILE, 2)
    }

    /// All of `f`, small enough for the preview.
    fn small(&self, f: &VideoFrame) -> ((u32, u32), Vec<u8>) {
        let shown = scale::shown_size(f, self.quarters(), self.video.pixel_aspect);
        let size = scale::fit(shown, PREVIEW_MAX);
        (size, scale::rgba(f, self.quarters(), [0.0, 0.0, 1.0, 1.0], size, 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Option<PathBuf> {
        let p = Path::new("/var/tmp/velo-fixtures").join(name);
        if !p.exists() {
            eprintln!("skip {name}: fixture missing");
            return None;
        }
        Some(p)
    }

    #[test]
    fn covers_for_every_kind_of_video() {
        for (name, size) in [
            ("h264_high.mp4", (1280, 720)),
            ("h264_high.mkv", (1280, 720)),
            ("hevc.mp4", (1280, 720)),
            ("hevc10.mkv", (1280, 720)),
            ("vp9.webm", (1280, 720)),
            ("av1.mkv", (1280, 720)),
            ("rotated.mp4", (720, 1280)),
            ("anamorphic.mp4", (1024, 576)),
        ] {
            let Some(path) = fixture(name) else { continue };
            // Not every computer can decode everything.
            let video = velo_demux::open(&path).unwrap().streams().iter().find(|s| s.kind == StreamKind::Video).cloned();
            if let Err(e) = velo_video::open(&video.unwrap(), Mode::Auto) {
                eprintln!("skip {name}: {e}");
                continue;
            }
            let (rgba, facts) = cover(&path, Mode::Auto, || false);
            let facts = facts.unwrap_or_else(|| panic!("{name}: not opened"));
            assert_eq!(facts.size, size, "{name}");
            assert!((facts.duration.unwrap() - 5_000_000).abs() < 200_000, "{name}: {facts:?}");
            let rgba = rgba.unwrap_or_else(|| panic!("{name}: no picture"));
            assert_eq!(rgba.len(), (TILE.0 * TILE.1 * 4) as usize);
            let (min, max) = rgba.chunks(4).fold((255, 0), |(a, b), p| (a.min(p[1]), b.max(p[1])));
            assert!(max - min > 100, "{name}: a flat picture");
        }
    }

    #[test]
    fn finds_the_exact_frame() {
        for mode in [Mode::Cpu, Mode::Auto] {
            let Some(path) = fixture("h264_high.mp4") else { return };
            let mut r = Reader::open(&path, mode, || false).unwrap();
            let frame = |n: Micros| n * 1_000_000 / 30;
            // However busy the machine is.
            let patience = Duration::from_secs(60);
            // On, across a keyframe, on within the same second, and back.
            for n in [10, 45, 50, 149, 3] {
                let got = r.picture_at(frame(n), patience).unwrap().pts;
                assert!((got - frame(n)).abs() < 2_000, "{mode:?} frame {n}: {got}");
            }
            // After the end: the last picture there is.
            assert!((r.picture_at(9_000_000, patience).unwrap().pts - frame(149)).abs() < 2_000, "{mode:?}");
        }
    }

    #[test]
    fn files_that_are_no_video_are_refused() {
        let path = std::env::temp_dir().join(format!("velo-thumb-{}.mp4", std::process::id()));
        std::fs::write(&path, "not a video").unwrap();
        assert!(matches!(cover(&path, Mode::Auto, || false), (None, None)));
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(cover(&path, Mode::Auto, || false), (None, None)));
    }

    #[test]
    fn a_preview_plays_in_real_time_until_something_else_is_wanted() {
        let Some(path) = fixture("h264_high.mp4") else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let w: Worker<Option<PathBuf>> = Worker::start("test", move |desk| {
            make_previews(desk, Mode::Cpu, |m| {
                if let Made::Preview { size, rgba, .. } = m {
                    let _ = tx.send((size, rgba.len()));
                }
            })
        });
        w.order(|p| *p = Some(path));
        let (size, len) = rx.recv_timeout(Duration::from_secs(5)).expect("a picture");
        assert_eq!((size, len), ((512, 288), 512 * 288 * 4));
        std::thread::sleep(Duration::from_secs(1));
        let n = rx.try_iter().count();
        // Never faster than the video; on a busy machine down to 5 a second.
        assert!((3..=36).contains(&n), "{n} pictures in a second of a 30 fps video");
        w.order(|p| *p = None);
        std::thread::sleep(Duration::from_millis(200));
        rx.try_iter().count();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rx.try_iter().count(), 0, "still playing");
    }

    #[test]
    fn clips_cover_long_videos_and_short_ones_play_whole() {
        assert_eq!(clips(Some(5_000_000)).0, [0]);
        assert_eq!(clips(None).0, [0]);
        let (starts, length) = clips(Some(100_000_000));
        assert_eq!(starts, [10_000_000, 35_000_000, 60_000_000, 85_000_000]);
        assert!(starts.windows(2).all(|w| w[0] + length <= w[1]));
    }

    #[test]
    fn the_shelf_drops_what_was_not_used_for_longest() {
        let key = |i: usize| Key::Frame("a".into(), i as Micros);
        let mut s = Shelf::default();
        let slots: HashSet<_> = (0..TILES).map(|i| s.put(key(i), true, None).unwrap()).collect();
        assert_eq!(slots.len(), TILES);
        let first = s.get(&key(0));
        let second = s.get(&key(1)).unwrap();
        for i in 2..TILES {
            s.get(&key(i));
        }
        s.get(&key(0));
        assert_eq!(s.put(key(999), true, None), Some(second));
        assert_eq!((s.get(&key(1)), s.get(&key(0))), (None, first));
        // Made twice: the same place.
        assert_eq!(s.put(key(0), true, None), first);
        assert!(s.missing(&key(1)) && !s.missing(&key(0)));
        assert_eq!(s.put(key(5000), false, None), None);
        assert!(s.failed(&key(5000)) && !s.missing(&key(5000)));
    }
}
