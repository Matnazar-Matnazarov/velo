//! Loads the pieces of a playlist one after the other, ahead of whoever plays
//! them, in the best quality that the network can carry.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use aes::Aes128;
use aes::cipher::{BlockCipherDecrypt, KeyInit};

use crate::playlist::{Key, List, Map, Part, Piece, Playlist, Variant};
use crate::stream::{PAUSES, State, is_hopeless, refusal};
use crate::{Client, Line, Response, Url};

/// Seconds loaded ahead, and the most that is held of them.
const AHEAD: f64 = 20.0;
const MOST: usize = 48 << 20;
/// Kept behind the reader while it is still finding out what it reads.
const BEHIND: u64 = 16 << 20;
/// Seconds of a film kept behind the reader, for whoever goes back a little,
/// and the most that is held of them.
const BACK: f64 = 12.0;
const BACK_MOST: usize = 12 << 20;
/// Playlists are text.
const LONGEST: u64 = 16 << 20;
/// With more than this in hand there is no need for a lower quality, and with
/// less no higher one is tried.
const PLENTY: f64 = 12.0;
/// How long a piece may take before a lower quality is thought of, if there is
/// nothing to play meanwhile.
const PATIENCE: Duration = Duration::from_millis(2500);
/// So many pieces in a row may be missing.
const MISSING: u32 = 3;

/// Bits in a second that came last, for the next choice of a quality. It
/// outlives a video: the network is the same.
static SPEED: AtomicU64 = AtomicU64::new(0);
/// Taken for it before anything has come.
const USUAL: u64 = 2_000_000;

/// The pieces of one playlist, or of several that show the same in different
/// qualities. Cheap to clone; loading ends when the last one is gone.
#[derive(Clone)]
pub struct Feed(Arc<Handle>);

struct Handle(Arc<Shared>);

impl Drop for Handle {
    fn drop(&mut self) {
        let mut h = self.0.held.lock().unwrap();
        h.closed = true;
        h.line.cut();
        h.runs.clear();
        self.0.changed.notify_all();
    }
}

struct Shared {
    client: Arc<Client>,
    /// The lowest quality first.
    variants: Vec<Variant>,
    /// The list that was loaded first, and of which variant it is.
    first: (usize, Arc<List>),
    live: bool,
    held: Mutex<Held>,
    changed: Condvar,
}

#[derive(Default)]
struct Held {
    /// Which thread loads: older ones end when they see another number.
    loader: u64,
    line: Arc<Line>,
    runs: VecDeque<Run>,
    /// Number of the run that began last, and of the one given out last.
    begun: u64,
    given: u64,
    /// The run to give out next, and from where, if someone has gone to what
    /// is held.
    turned: Option<(u64, u64)>,
    /// The run that is read, and how far.
    reader: (u64, u64),
    /// Nothing comes after the last run.
    over: bool,
    /// The broadcast has gone on without us.
    lapsed: bool,
    stops: u32,
    /// Nobody can go back in a broadcast.
    live: bool,
    broken: Option<(io::ErrorKind, String)>,
    closed: bool,
}

/// Pieces that belong together: one after the other they are one file.
struct Run {
    id: u64,
    start: f64,
    era: u64,
    /// What each file of this kind begins with.
    map: Arc<[u8]>,
    parts: VecDeque<Loaded>,
    len: u64,
    done: bool,
    /// Whoever reads it goes only forward from now on.
    settled: bool,
}

struct Loaded {
    /// Where it is in the run.
    at: u64,
    data: Vec<u8>,
    /// How long it will be.
    len: Option<u64>,
    /// When it begins, and how long it lasts.
    clock: f64,
    seconds: f64,
}

impl Loaded {
    fn end(&self) -> u64 {
        self.at + self.data.len() as u64
    }

    /// Seconds of it that are here and lie behind `at`.
    fn ahead(&self, at: u64) -> f64 {
        let Some(len) = self.len.filter(|l| *l > 0) else { return 0.0 };
        self.seconds * self.end().saturating_sub(at.max(self.at)) as f64 / len as f64
    }
}

impl Held {
    fn ahead(&self) -> f64 {
        let (run, at) = self.reader;
        let from = |r: &Run| if r.id == run { at } else { 0 };
        self.runs.iter().filter(|r| r.id >= run).flat_map(|r| r.parts.iter().map(move |p| p.ahead(from(r)))).sum()
    }

    fn bytes(&self) -> usize {
        self.runs.iter().flat_map(|r| &r.parts).map(|p| p.data.len()).sum()
    }

    /// Where the reader is, in seconds.
    fn now(&self) -> f64 {
        let (run, at) = self.reader;
        let Some(r) = self.runs.iter().find(|r| r.id == run) else { return 0.0 };
        let p = r.parts.get(r.parts.partition_point(|p| p.end() <= at)).or(r.parts.back());
        p.map_or(r.start, |p| p.clock + p.seconds - p.ahead(at).min(p.seconds))
    }

    /// Lets go of what lies too far behind the reader.
    fn forget(&mut self) {
        let ((run, at), now) = (self.reader, self.now());
        let mut behind: usize = self
            .runs
            .iter()
            .flat_map(|r| r.parts.iter().filter(move |p| r.id < run || r.id == run && p.end() <= at))
            .map(|p| p.data.len())
            .sum();
        while let Some(r) = self.runs.front_mut().filter(|r| r.id <= run) {
            let Some(p) = r.parts.front() else {
                if r.id == run {
                    return;
                }
                self.runs.pop_front();
                continue;
            };
            let keep = if r.settled { 0 } else { BEHIND };
            // The last one may still be growing.
            let is_read = r.id == run && (r.parts.len() == 1 || p.end() + keep > at);
            let is_near = !self.live && p.clock + p.seconds > now - BACK && behind <= BACK_MOST;
            if is_read || is_near {
                return;
            }
            behind -= p.data.len();
            r.parts.pop_front();
        }
    }

    /// Goes to `to` seconds if that is held, while loading goes on where it is.
    fn turn(&mut self, to: f64) -> bool {
        if self.broken.is_some() || self.live {
            return false;
        }
        let to = to + 0.05;
        // The latest one: some of it may have come in two qualities.
        let found = self.runs.iter().enumerate().rev().find_map(|(r, run)| {
            Some((r, run.parts.iter().rposition(|p| (p.clock..p.clock + p.seconds).contains(&to))?))
        });
        let Some((r, i)) = found else { return false };
        let run = &mut self.runs[r];
        run.settled = false;
        self.reader = (run.id, run.parts[i].at);
        (self.given, self.turned) = (run.id - 1, Some(self.reader));
        true
    }
}

/// One file made of pieces, as long as they fit together.
pub struct Chain {
    feed: Feed,
    run: u64,
    /// It begins with these, and goes on with the run from there.
    map: Arc<[u8]>,
    from: u64,
}

/// What `next` gives.
pub struct Next {
    pub chain: Chain,
    /// Seconds from the start of it all.
    pub start: f64,
    /// Timestamps go on from those of other runs with the same number.
    pub era: u64,
}

impl Chain {
    /// Fills `to` with what is at `at`, or as much as there is before the end.
    pub fn read_at(&self, to: &mut [u8], at: u64) -> io::Result<usize> {
        let map = self.map.get(at as usize..).unwrap_or_default();
        let mut n = map.len().min(to.len());
        to[..n].copy_from_slice(&map[..n]);
        if n == to.len() {
            return Ok(n);
        }
        // From here on places are those in the run.
        let at = (at + self.from).wrapping_sub(self.map.len() as u64);
        let mut h = self.feed.lock();
        let done = loop {
            let here = at.wrapping_add(n as u64);
            if h.stops > 0 || h.closed {
                break Err(io::Error::other("stopped"));
            }
            let Some(r) = h.runs.iter().find(|r| r.id == self.run) else { break Err(io::Error::other("stopped")) };
            if r.parts.front().is_some_and(|p| here < p.at) {
                break Err(io::Error::other("this has been let go of"));
            }
            let i = r.parts.partition_point(|p| p.end() <= here);
            for p in r.parts.range(i..) {
                if n == to.len() {
                    break;
                }
                let there = (at.wrapping_add(n as u64) - p.at) as usize;
                let k = p.data.len().saturating_sub(there).min(to.len() - n);
                to[n..n + k].copy_from_slice(&p.data[there..there + k]);
                n += k;
            }
            let here = at.wrapping_add(n as u64);
            let over = r.done && here >= r.len;
            h.reader = (self.run, here);
            h.forget();
            if n == to.len() || over {
                break Ok(n);
            }
            if let Some((kind, why)) = &h.broken {
                break Err(io::Error::new(*kind, why.clone()));
            }
            self.feed.0.0.changed.notify_all();
            h = self.feed.0.0.changed.wait(h).unwrap();
        };
        drop(h);
        // There may be room again.
        self.feed.0.0.changed.notify_all();
        done
    }

    /// Reading goes only forward from now on.
    pub fn settle(&self) {
        let mut h = self.feed.lock();
        if let Some(r) = h.runs.iter_mut().find(|r| r.id == self.run) {
            r.settled = true;
        }
    }
}

impl Feed {
    /// `first` is the list of one of the variants, if it is there already.
    pub fn open(client: &Arc<Client>, mut variants: Vec<Variant>, first: Option<List>) -> io::Result<Feed> {
        variants.sort_by_key(|v| v.bandwidth);
        let i = best(&variants, SPEED.load(Ordering::Relaxed));
        let first = match first {
            Some(l) => l,
            None => load_list(client, &variants[i].url, &Line::default()).map_err(|e| e.0)?,
        };
        if first.pieces.is_empty() && first.ended {
            return Err(io::Error::other("an empty playlist"));
        }
        let shared = Shared {
            client: client.clone(),
            live: !first.ended,
            first: (i, Arc::new(first)),
            variants,
            held: Mutex::default(),
            changed: Condvar::new(),
        };
        Ok(Feed(Arc::new(Handle(Arc::new(shared)))))
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.0.held.lock().unwrap()
    }

    /// A broadcast: there is only what is sent now.
    pub fn is_live(&self) -> bool {
        self.0.0.live
    }

    /// How long it is, if it has an end.
    pub fn seconds(&self) -> Option<f64> {
        (!self.0.0.live).then(|| self.0.0.first.1.seconds())
    }

    /// Where its pieces begin, in seconds.
    pub fn starts(&self) -> Vec<f64> {
        if self.0.0.live { Vec::new() } else { self.0.0.first.1.pieces.iter().map(|p| p.start).collect() }
    }

    /// Goes on with the piece that is on at `to` seconds. Of a broadcast it is
    /// the one that is sent now, which counts as being on at `to`.
    pub fn go(&self, to: f64) {
        let mut h = self.lock();
        if h.turn(to) {
            drop(h);
            self.0.0.changed.notify_all();
            return;
        }
        h.live = self.0.0.live;
        h.line.cut();
        h.loader += 1;
        h.line = Arc::default();
        h.runs.clear();
        (h.given, h.turned) = (h.begun, None);
        h.reader = (h.begun + 1, 0);
        (h.over, h.lapsed, h.broken) = (false, false, None);
        let shared = self.0.0.clone();
        let mut lists: Vec<_> = shared.variants.iter().map(|_| None).collect();
        // That of a broadcast is out of date the next time.
        if !shared.live || h.loader == 1 {
            lists[shared.first.0] = Some((shared.first.1.clone(), Instant::now()));
        }
        let loader = Loader { id: h.loader, line: h.line.clone(), lists, keys: HashMap::new(), map: None, shared };
        let made = std::thread::Builder::new().name("velo-feed".into()).stack_size(256 << 10).spawn(move || {
            let mut loader = loader;
            let _ = loader.work(to);
        });
        if let Err(e) = made {
            h.broken = Some((e.kind(), e.to_string()));
        }
        drop(h);
        self.0.0.changed.notify_all();
    }

    /// The next run as soon as something of it is there; `None` at the end, or
    /// when a broadcast `has_lapsed`.
    pub fn next(&self) -> io::Result<Option<Next>> {
        let mut h = self.lock();
        loop {
            if h.stops > 0 || h.closed {
                return Err(io::Error::other("stopped"));
            }
            let given = h.given;
            let turned = h.turned;
            let from = |r: &Run| turned.filter(|t| t.0 == r.id).map_or(0, |t| t.1);
            if let Some(r) = h.runs.iter().find(|r| r.id > given && r.len > from(r)) {
                let (run, era, from, map) = (r.id, r.era, from(r), r.map.clone());
                let start = r.parts.iter().find(|p| p.at == from).map_or(r.start, |p| p.clock);
                (h.given, h.turned) = (run, None);
                h.reader = (run, from);
                h.forget();
                return Ok(Some(Next { chain: Chain { feed: self.clone(), run, map, from }, start, era }));
            }
            if h.over || h.lapsed {
                return Ok(None);
            }
            if let Some((kind, why)) = &h.broken {
                return Err(io::Error::new(*kind, why.clone()));
            }
            h = self.0.0.changed.wait(h).unwrap();
        }
    }

    /// The pieces that were to come next are no longer to be had: whoever plays
    /// has to `go` on with what is sent now.
    pub fn has_lapsed(&self) -> bool {
        self.lock().lapsed
    }

    pub fn state(&self) -> State {
        let h = self.lock();
        let ahead = h.ahead();
        State { ahead, full: h.over || h.broken.is_some() || ahead >= AHEAD || h.bytes() >= MOST }
    }

    pub fn broken(&self) -> Option<String> {
        self.lock().broken.as_ref().map(|b| b.1.clone())
    }

    pub fn stop(&self) {
        self.lock().stops += 1;
        self.0.0.changed.notify_all();
    }

    pub fn go_on(&self) {
        let mut h = self.lock();
        h.stops = h.stops.saturating_sub(1);
    }

    pub fn is_stopped(&self) -> bool {
        self.lock().stops > 0
    }
}

/// The best quality that so many bits in a second can carry.
fn best(variants: &[Variant], speed: u64) -> usize {
    let speed = if speed == 0 { USUAL } else { speed };
    variants.iter().rposition(|v| v.bandwidth.saturating_mul(5) / 4 <= speed).unwrap_or(0)
}

/// What went wrong, and whether trying again is of no use.
type Trouble = (io::Error, bool);

fn load_list(client: &Arc<Client>, url: &Url, line: &Line) -> Result<List, Trouble> {
    let r = client.get(url, None, line).map_err(|e| (e, false))?;
    if r.status != 200 {
        return Err((refusal(r.status), is_hopeless(r.status)));
    }
    let base = r.url.clone();
    let mut text = Vec::new();
    r.take(LONGEST).read_to_end(&mut text).map_err(|e| (e, false))?;
    match Playlist::parse(&String::from_utf8_lossy(&text), &base) {
        Ok(Playlist::Media(l)) => Ok(l),
        Ok(Playlist::Master(_)) => Err((io::Error::other("a playlist of playlists of playlists"), true)),
        Err(e) => Err((io::Error::other(e), true)),
    }
}

/// Undoes AES-128 in the chained way that playlists use it.
struct Cipher {
    key: Aes128,
    before: [u8; 16],
    /// Not enough for a block yet, or the last one, which has the padding.
    rest: Vec<u8>,
}

impl Cipher {
    fn new(key: &[u8; 16], iv: [u8; 16]) -> Self {
        Self { key: Aes128::new(key.into()), before: iv, rest: Vec::new() }
    }

    fn block(&mut self, b: &[u8; 16], out: &mut Vec<u8>) {
        let mut plain = (*b).into();
        self.key.decrypt_block(&mut plain);
        out.extend(plain.iter().zip(self.before).map(|(p, b)| p ^ b));
        self.before = *b;
    }

    fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        self.rest.extend_from_slice(data);
        let all = std::mem::take(&mut self.rest);
        let n = all.len().saturating_sub(1) / 16;
        for b in all[..n * 16].as_chunks::<16>().0 {
            self.block(b, out);
        }
        self.rest = all[n * 16..].to_vec();
    }

    fn finish(&mut self, out: &mut Vec<u8>) {
        if let Ok(b) = <[u8; 16]>::try_from(self.rest.as_slice()) {
            self.block(&b, out);
            let padding = out.last().map_or(0, |n| *n as usize);
            if (1..=16).contains(&padding) {
                out.truncate(out.len() - padding);
            }
        }
    }
}

/// Nobody needs this any more.
struct Over;

/// How loading a piece went.
enum Came {
    Whole,
    /// The network is too slow for this quality.
    Slow,
    Missing,
}

/// The work of one thread.
struct Loader {
    shared: Arc<Shared>,
    id: u64,
    line: Arc<Line>,
    /// The lists of the variants, and when they were loaded.
    lists: Vec<Option<(Arc<List>, Instant)>>,
    keys: HashMap<String, [u8; 16]>,
    map: Option<(Map, Arc<[u8]>)>,
}

impl Loader {
    fn lock(&self) -> Result<MutexGuard<'_, Held>, Over> {
        let h = self.shared.held.lock().unwrap();
        if h.closed || h.loader != self.id { Err(Over) } else { Ok(h) }
    }

    fn sleep(&self, time: Duration) -> Result<(), Over> {
        let until = Instant::now() + time;
        let mut h = self.lock()?;
        while let Some(left) = until.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
            h = self.shared.changed.wait_timeout(h, left).unwrap().0;
            if h.closed || h.loader != self.id {
                return Err(Over);
            }
        }
        Ok(())
    }

    /// Returns how much is loaded ahead, once there is room for more.
    fn wait_for_room(&self) -> Result<f64, Over> {
        let mut h = self.lock()?;
        loop {
            let ahead = h.ahead();
            if ahead < AHEAD && h.bytes() < MOST {
                return Ok(ahead);
            }
            h = self.shared.changed.wait(h).unwrap();
            if h.closed || h.loader != self.id {
                return Err(Over);
            }
        }
    }

    /// Does `what` until it works or there is no hope; then nothing more comes.
    fn insist<T>(
        &mut self,
        mut what: impl FnMut(&mut Self) -> Result<T, Trouble>,
    ) -> Result<Result<T, io::Error>, Over> {
        for pause in PAUSES.iter().map(Some).chain([None]) {
            match what(self) {
                Ok(t) => return Ok(Ok(t)),
                Err((e, true)) => return Ok(Err(e)),
                Err((e, false)) => {
                    drop(self.lock()?);
                    log::warn!("{e}");
                    match pause {
                        Some(ms) => self.sleep(Duration::from_millis(*ms))?,
                        None => return Err(self.give_up(e)),
                    }
                }
            }
        }
        Err(Over)
    }

    fn give_up(&self, e: io::Error) -> Over {
        if let Ok(mut h) = self.lock() {
            h.broken = Some((e.kind(), e.to_string()));
            self.shared.changed.notify_all();
        }
        Over
    }

    fn list(&mut self, v: usize) -> Result<Arc<List>, Over> {
        if let Some((l, _)) = &self.lists[v] {
            return Ok(l.clone());
        }
        let asked = Instant::now();
        let url = self.shared.variants[v].url.clone();
        match self.insist(|s| load_list(&s.shared.client, &url, &s.line))? {
            Ok(l) => {
                log::trace!(
                    "list of {}: from {}, {} pieces, {:.1} s each",
                    self.shared.variants[v].bandwidth,
                    l.first,
                    l.pieces.len(),
                    l.target
                );
                let l = Arc::new(l);
                self.lists[v] = Some((l.clone(), asked));
                Ok(l)
            }
            Err(e) => Err(self.give_up(e)),
        }
    }

    /// Loads the list of a broadcast again, when there may be more in it.
    fn renew(&mut self, v: usize) -> Result<(), Over> {
        let Some((old, asked)) = self.lists[v].clone() else { return Ok(()) };
        let usual = Duration::from_secs_f64(old.target.clamp(0.2, 30.0));
        // Half as long if there was nothing new the last time.
        let since = asked.elapsed();
        self.sleep(if since < usual { usual - since } else { Duration::ZERO })?;
        loop {
            self.lists[v] = None;
            let new = self.list(v)?;
            let last = |l: &List| l.first + l.pieces.len() as u64;
            if new.ended || last(&new) != last(&old) {
                return Ok(());
            }
            self.sleep(usual / 2)?;
        }
    }

    /// The quality for the next piece.
    fn choose(&self, now: Option<usize>, ahead: f64) -> usize {
        let fit = best(&self.shared.variants, SPEED.load(Ordering::Relaxed));
        match now {
            Some(now) if fit > now && ahead < PLENTY => now,
            Some(now) if fit < now && ahead >= PLENTY => now,
            _ => fit,
        }
    }

    fn work(&mut self, to: f64) -> Result<(), Over> {
        // Media time of the next piece, and which one it is in the list of `v`.
        let mut clock = to;
        let mut v = self.shared.first.0;
        let mut at: Option<u64> = None;
        // What the last piece had in common with those before.
        let mut before: Option<(usize, u64, Option<Map>)> = None;
        let mut missing = 0;
        // Number and era of the last piece.
        let mut last: Option<(u64, u64)> = None;
        let live = self.shared.live;
        loop {
            let ahead = self.wait_for_room()?;
            let wanted = self.choose(before.as_ref().map(|b| b.0), ahead);
            if wanted != v {
                let rate = |v: usize| self.shared.variants[v].bandwidth / 1000;
                log::debug!("{} kbit/s after {}", rate(wanted), rate(v));
                v = wanted;
                if live {
                    // What is held of it may be old.
                    self.lists[v] = None;
                } else {
                    at = None;
                }
            }
            let list = self.list(v)?;
            if !live && before.is_some() && clock >= list.seconds() - 0.05 {
                self.finish()?;
                return Ok(());
            }
            // Numbers count the pieces of a broadcast for all time.
            let number = *at.get_or_insert_with(|| match live {
                true => list.first + list.now() as u64,
                false => {
                    let i = list.at(clock + 0.05);
                    let next = list.pieces.get(i + 1).is_some_and(|p| p.start - clock < clock - list.pieces[i].start);
                    list.first + (i + (next && before.is_some()) as usize) as u64
                }
            });
            let Some(i) = number.checked_sub(list.first) else {
                self.lapse(live)?;
                return Ok(());
            };
            let Some(mut piece) = list.pieces.get(i as usize).cloned() else {
                if list.ended {
                    self.finish()?;
                    return Ok(());
                }
                // After a restart of the server the numbers begin anew.
                if number > list.first + list.pieces.len() as u64 + 5 {
                    self.lapse(true)?;
                    return Ok(());
                }
                self.renew(v)?;
                continue;
            };
            if !live {
                clock = piece.start;
            } else if let Some((number, era)) = last {
                // Lists that move on often do not say how many breaks have left
                // them: what counts are those since the last piece.
                let same = number.checked_sub(list.first).and_then(|i| list.pieces.get(i as usize));
                piece.era = era + same.map_or(1, |p| piece.era - p.era);
            }
            log::trace!("piece {number}, {ahead:.1} s ahead");
            let kind = (v, piece.era, piece.map.clone());
            let came =
                if piece.gap { Came::Missing } else { self.piece(&piece, before.as_ref() == Some(&kind), clock, v)? };
            match came {
                Came::Whole => {
                    missing = 0;
                    before = Some(kind);
                }
                // The same again, in a quality that is chosen anew.
                Came::Slow => {
                    before = Some((v, u64::MAX, None));
                    continue;
                }
                Came::Missing => {
                    missing += 1;
                    before = before.map(|b| (b.0, u64::MAX, None));
                    if missing >= MISSING {
                        return Err(self.give_up(io::Error::new(io::ErrorKind::NotFound, "pieces are missing")));
                    }
                }
            }
            last = Some((number, piece.era));
            at = Some(number + 1);
            clock += piece.seconds;
        }
    }

    fn finish(&self) -> Result<(), Over> {
        let mut h = self.lock()?;
        h.over = true;
        h.runs.iter_mut().for_each(|r| r.done = true);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn lapse(&self, live: bool) -> Result<(), Over> {
        self.finish()?;
        let mut h = self.lock()?;
        (h.over, h.lapsed) = (!live, live);
        self.shared.changed.notify_all();
        Ok(())
    }

    /// Loads a small file at once.
    fn small(&mut self, url: &Url, part: Option<Part>) -> Result<Result<Vec<u8>, io::Error>, Over> {
        self.insist(|s| {
            let mut r = s.ask(url, part.map(|(first, len)| (first, Some(len))))?;
            let mut b = Vec::new();
            let most = part.map_or(LONGEST, |p| p.1.min(LONGEST));
            (&mut r).take(most).read_to_end(&mut b).map_err(|e| (e, false))?;
            Ok(b)
        })
    }

    /// Asks for a file or a part of it; the answer begins with that.
    fn ask(&self, url: &Url, part: Option<(u64, Option<u64>)>) -> Result<Response, Trouble> {
        let range = part.map(|(first, len)| (first, len.map(|l| first + l.max(1) - 1)));
        let mut r = self.shared.client.get(url, range, &self.line).map_err(|e| (e, false))?;
        match (r.status, part) {
            (200, None) | (206, Some(_)) => Ok(r),
            (200, Some((first, _))) => {
                io::copy(&mut (&mut r).take(first), &mut io::sink()).map_err(|e| (e, false))?;
                Ok(r)
            }
            _ => Err((refusal(r.status), is_hopeless(r.status))),
        }
    }

    fn key(&mut self, k: &Key) -> Result<Option<[u8; 16]>, Over> {
        let name = k.url.to_string();
        if let Some(k) = self.keys.get(&name) {
            return Ok(Some(*k));
        }
        match self.small(&k.url, None)?.map(|b| <[u8; 16]>::try_from(b.as_slice())) {
            Ok(Ok(b)) => {
                self.keys.insert(name, b);
                Ok(Some(b))
            }
            Ok(Err(_)) => Err(self.give_up(io::Error::other("the key is none"))),
            Err(e) => Err(self.give_up(e)),
        }
    }

    /// Loads a piece, into the run of the one before if it `goes_on`.
    fn piece(&mut self, p: &Piece, goes_on: bool, clock: f64, v: usize) -> Result<Came, Over> {
        let key = match &p.key {
            Some(k) => self.key(k)?.map(|b| (b, k.iv)),
            None => None,
        };
        if let Some(m) = p.map.as_ref().filter(|_| !goes_on)
            && self.map.as_ref().is_none_or(|(of, _)| of != m)
        {
            match self.small(&m.0, m.1)? {
                Ok(b) => self.map = Some((m.clone(), b.into())),
                Err(e) => return Err(self.give_up(e)),
            }
        }
        let mut h = self.lock()?;
        if !goes_on {
            h.runs.iter_mut().for_each(|r| r.done = true);
            h.begun += 1;
            let run = Run {
                id: h.begun,
                start: clock,
                era: p.era,
                map: self.map.as_ref().filter(|_| p.map.is_some()).map_or_else(Arc::default, |(_, b)| b.clone()),
                parts: VecDeque::new(),
                len: 0,
                done: false,
                settled: false,
            };
            h.runs.push_back(run);
        }
        // Whoever reads may have gone past the last run already.
        if let Some(r) = h.runs.back_mut() {
            r.parts.push_back(Loaded { at: r.len, data: Vec::new(), len: None, clock, seconds: p.seconds });
        }
        drop(h);
        let mut l = Loading {
            began: Instant::now(),
            flows: None,
            v,
            raw: 0,
            cipher: key.map(|(key, iv)| Cipher::new(&key, iv)),
        };
        let came = loop {
            let old = l.raw;
            let trouble = match self.load(p, &mut l) {
                Err((e, false)) if l.raw == old => {
                    log::warn!("{}: {e}", p.url.name());
                    // Nothing came at all: with pauses from now on.
                    match self.insist(|s| s.load(p, &mut l))? {
                        Ok(came) => break came,
                        Err(e) => (e, true),
                    }
                }
                Err(trouble) => trouble,
                Ok(came) => break came,
            };
            drop(self.lock()?);
            log::warn!("{}: {} after {} bytes", p.url.name(), trouble.0, l.raw);
            if trouble.1 {
                break Came::Missing;
            }
        };
        let (had, began) = (l.raw, l.began);
        if matches!(came, Came::Whole) && had > 64 << 10 {
            let now = (had as f64 * 8.0 / began.elapsed().as_secs_f64().max(0.001)) as u64;
            let old = SPEED.load(Ordering::Relaxed);
            SPEED.store(if old == 0 { now } else { old / 5 * 3 + now / 5 * 2 }, Ordering::Relaxed);
        }
        let mut h = self.lock()?;
        if let Some(l) = h.runs.back_mut().and_then(|r| r.parts.back_mut()) {
            l.len = Some(l.data.len() as u64);
        }
        self.shared.changed.notify_all();
        Ok(came)
    }

    /// One request for a piece, or for what is still missing of it.
    fn load(&mut self, p: &Piece, l: &mut Loading) -> Result<Came, Trouble> {
        let gone = |_| (io::Error::other("ended"), true);
        let part = match p.part {
            Some((first, len)) => Some((first + l.raw, Some(len - l.raw.min(len)))),
            None => (l.raw > 0).then_some((l.raw, None)),
        };
        let mut r = match self.ask(&p.url, part) {
            // It broke off right at the end.
            Err(_) if l.raw > 0 && part.is_some_and(|p| p.1 == Some(0)) => return Ok(Came::Whole),
            r => r?,
        };
        let mut left = p.part.map_or(u64::MAX, |(_, len)| len - l.raw.min(len));
        let whole = r.len().map(|n| n.min(left) + l.raw);
        let (mut buf, mut out) = (vec![0; 32 << 10], Vec::new());
        loop {
            let most = left.min(buf.len() as u64) as usize;
            let n = r.read(&mut buf[..most]).map_err(|e| (e, false))?;
            left -= n as u64;
            l.raw += n as u64;
            let new = match &mut l.cipher {
                Some(c) => {
                    out.clear();
                    if n == 0 {
                        c.finish(&mut out)
                    } else {
                        c.push(&buf[..n], &mut out)
                    }
                    &out[..]
                }
                None => &buf[..n],
            };
            let mut h = self.lock().map_err(gone)?;
            if !new.is_empty()
                && let Some(run) = h.runs.back_mut()
                && let Some(last) = run.parts.back_mut()
            {
                last.data.extend_from_slice(new);
                last.len = whole;
                run.len += new.len() as u64;
                self.shared.changed.notify_all();
            }
            if n == 0 {
                return Ok(Came::Whole);
            }
            // Something lower may be here before the rest of this.
            let time = l.flows.get_or_insert_with(Instant::now).elapsed().as_secs_f64();
            if l.v > 0 && time > 1.0 && l.began.elapsed() > PATIENCE && h.ahead() < 2.0 {
                let speed = l.raw as f64 / time;
                let variants = &self.shared.variants;
                let other = &variants[best(variants, (speed * 8.0) as u64).min(l.v - 1)];
                let rest = whole.map_or(0, |w| w.saturating_sub(l.raw)) as f64;
                if rest > 1.5 * p.seconds * other.bandwidth as f64 / 8.0 {
                    SPEED.store((speed * 8.0) as u64, Ordering::Relaxed);
                    return Ok(Came::Slow);
                }
            }
        }
    }
}

/// A piece that is on its way.
struct Loading {
    began: Instant,
    /// When the first of it came.
    flows: Option<Instant>,
    /// The variant it is of.
    v: usize,
    /// Bytes that have come.
    raw: u64,
    cipher: Option<Cipher>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Server, Way};
    use aes::cipher::BlockCipherEncrypt;

    /// `SPEED` is one for all, so those who set it take turns.
    static TURN: Mutex<()> = Mutex::new(());

    fn bytes(seed: usize, len: usize) -> Vec<u8> {
        (0..len).map(|i| ((i + seed * 7919).wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    fn variant(server: &Server, path: &str, bandwidth: u64) -> Variant {
        Variant { url: server.url(path), bandwidth, height: 0, codecs: String::new(), audio: None }
    }

    fn open(server: &Server) -> Feed {
        Feed::open(&Arc::default(), vec![variant(server, "/a.m3u8", 1_000_000)], None).unwrap()
    }

    /// All of a run.
    fn all(n: &Next) -> io::Result<Vec<u8>> {
        let (mut out, mut b) = (Vec::new(), vec![0; 7000]);
        loop {
            let n = n.chain.read_at(&mut b, out.len() as u64)?;
            out.extend_from_slice(&b[..n]);
            if n < b.len() {
                return Ok(out);
            }
        }
    }

    #[test]
    fn a_film_in_pieces_is_one_file() {
        let server = Server::new(0, Way { cut_after: Some(60_000), ..Way::default() });
        let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n".to_string();
        for i in 0..6 {
            server.put(&format!("/{i}.ts"), bytes(i, 100_000 + i));
            list += &format!("{}#EXTINF:4,\n{i}.ts\n", if i == 4 { "#EXT-X-DISCONTINUITY\n" } else { "" });
        }
        server.put("/a.m3u8", list + "#EXT-X-ENDLIST\n");
        let f = open(&server);
        assert_eq!((f.is_live(), f.seconds(), f.starts().len()), (false, Some(24.0), 6));
        f.go(0.0);
        let first = f.next().unwrap().unwrap();
        assert_eq!((first.start, first.era), (0.0, 0));
        assert!(all(&first).unwrap() == (0..4).flat_map(|i| bytes(i, 100_000 + i)).collect::<Vec<_>>());
        let second = f.next().unwrap().unwrap();
        assert_eq!((second.start, second.era), (16.0, 1));
        assert!(all(&second).unwrap() == (4..6).flat_map(|i| bytes(i, 100_000 + i)).collect::<Vec<_>>());
        assert!(f.next().unwrap().is_none() && !f.has_lapsed());
        // Back into the middle of the second piece.
        f.go(6.0);
        let n = f.next().unwrap().unwrap();
        assert_eq!(n.start, 4.0);
        assert!(all(&n).unwrap().starts_with(&bytes(1, 100_001)));
        // What was read before that is of no use any more.
        assert!(first.chain.read_at(&mut [0; 4], 0).is_err());
    }

    #[test]
    fn locked_pieces_are_opened() {
        let server = Server::new(0, Way { cut_after: Some(30_000), ..Way::default() });
        let key = *b"0123456789abcdef";
        let mut list =
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n"
                .to_string();
        server.put("/key", key);
        // Also one that fills its last block.
        for (i, len) in [70_000, 65_536, 5].into_iter().enumerate() {
            let mut plain = bytes(i, len);
            plain.resize(len + 16 - len % 16, (16 - len % 16) as u8);
            let mut before = (5 + i as u128).to_be_bytes();
            for b in plain.as_chunks_mut::<16>().0 {
                b.iter_mut().zip(before).for_each(|(b, x)| *b ^= x);
                let mut x = (*b).into();
                Aes128::new(&key.into()).encrypt_block(&mut x);
                *b = x.into();
                before = *b;
            }
            server.put(&format!("/{i}.ts"), plain);
            list += &format!("#EXTINF:4,\n{i}.ts\n");
        }
        server.put("/a.m3u8", list + "#EXT-X-ENDLIST\n");
        let f = open(&server);
        f.go(0.0);
        let got = all(&f.next().unwrap().unwrap()).unwrap();
        assert!(got == [bytes(0, 70_000), bytes(1, 65_536), bytes(2, 5)].concat());
    }

    #[test]
    fn parts_of_one_file_with_what_comes_first() {
        let server = Server::new(0, Way::default());
        let file = bytes(3, 50_000);
        server.put("/f.mp4", file.clone());
        let list = "#EXTM3U\n#EXT-X-MAP:URI=\"f.mp4\",BYTERANGE=\"1000@0\"\n#EXT-X-BYTERANGE:20000@1000\n#EXTINF:4,\nf.mp4\n\
                    #EXT-X-BYTERANGE:29000\n#EXTINF:4,\nf.mp4\n#EXT-X-ENDLIST\n";
        server.put("/a.m3u8", list);
        let f = open(&server);
        f.go(0.0);
        assert!(all(&f.next().unwrap().unwrap()).unwrap() == file);
        // From the middle, too, it begins with the same.
        f.go(5.0);
        let n = f.next().unwrap().unwrap();
        assert!(n.start == 4.0 && all(&n).unwrap() == [&file[..1000], &file[21_000..]].concat());
    }

    /// A little back or forth nothing is loaded again.
    #[test]
    fn what_is_held_is_not_asked_for_again() {
        let server = Server::new(0, Way::default());
        let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"map\"\n".to_string();
        server.put("/map", b"map".to_vec());
        for i in 0..12 {
            server.put(&format!("/{i}.m4s"), bytes(i, 10_000));
            list += &format!("#EXTINF:4,\n{i}.m4s\n");
        }
        server.put("/a.m3u8", list + "#EXT-X-ENDLIST\n");
        let f = open(&server);
        f.go(0.0);
        let full = || {
            while !f.state().full {
                std::thread::sleep(Duration::from_millis(2))
            }
        };
        let from = |i: usize, n: usize| [b"map".to_vec(), (i..i + n).flat_map(|i| bytes(i, 10_000)).collect()].concat();
        let read = |n: &Next, i: usize, count: usize| {
            let mut b = vec![0; 3 + count * 10_000];
            assert!(n.chain.read_at(&mut b, 0).unwrap() == b.len() && b == from(i, count), "from {i}");
        };
        let n = f.next().unwrap().unwrap();
        read(&n, 0, 2);
        n.chain.settle();
        full();
        // The list, the map and the pieces up to 28 s.
        assert_eq!(server.requests(), 9);
        for (to, i) in [(5.0, 1), (0.0, 0), (4.0, 1)] {
            f.go(to);
            let n = f.next().unwrap().unwrap();
            assert_eq!(n.start, 4.0 * i as f64);
            read(&n, i, 1);
            n.chain.settle();
        }
        assert_eq!(server.requests(), 9);
        // The rest is loaded as usual, and what is long past is let go of.
        f.go(25.0);
        let n = f.next().unwrap().unwrap();
        assert_eq!(n.start, 24.0);
        n.chain.settle();
        assert!(all(&n).unwrap() == from(6, 6));
        assert_eq!(server.requests(), 14);
        f.go(0.0);
        read(&f.next().unwrap().unwrap(), 0, 2);
        assert!(server.requests() > 14);
    }

    #[test]
    fn a_broadcast_goes_on_and_may_run_away() {
        let server = Server::new(0, Way::default());
        let list = |first: usize, n: usize| {
            let pieces: String = (first..first + n).map(|i| format!("#EXTINF:0.2,\n{i}.ts\n")).collect();
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:0.2\n#EXT-X-MEDIA-SEQUENCE:{first}\n{pieces}")
        };
        for i in 0..40 {
            server.put(&format!("/{i}.ts"), bytes(i, 1000));
        }
        server.put("/a.m3u8", list(10, 6));
        let f = open(&server);
        assert!(f.is_live() && f.seconds().is_none());
        f.go(50.0);
        let n = f.next().unwrap().unwrap();
        assert_eq!(n.start, 50.0);
        let mut b = vec![0; 3000];
        assert_eq!(n.chain.read_at(&mut b, 0).unwrap(), 3000);
        assert!(b == [bytes(13, 1000), bytes(14, 1000), bytes(15, 1000)].concat());
        // More of it comes while someone waits.
        let later = std::thread::scope(|s| {
            let t = s.spawn(|| n.chain.read_at(&mut [0; 1000], 3000).map(|k| (k, Instant::now())));
            std::thread::sleep(Duration::from_millis(100));
            let put = Instant::now();
            server.put("/a.m3u8", list(12, 5));
            let (k, at) = t.join().unwrap().unwrap();
            assert_eq!(k, 1000);
            at - put
        });
        assert!(later < Duration::from_secs(1), "{later:?}");
        // While nobody looked it went far ahead.
        server.put("/a.m3u8", list(30, 5));
        assert!(all(&n).unwrap().len() == 4000);
        assert!(f.next().unwrap().is_none() && f.has_lapsed());
        f.go(51.0);
        let n = f.next().unwrap().unwrap();
        assert!(n.start == 51.0 && n.chain.read_at(&mut b, 0).unwrap() == 3000 && b[..1000] == bytes(32, 1000));
    }

    /// A break in a broadcast is one break, also when it has left the list.
    #[test]
    fn breaks_that_leave_the_list() {
        let server = Server::new(0, Way::default());
        let list = |first: usize, n: usize| {
            let mut l = format!("#EXTM3U\n#EXT-X-TARGETDURATION:0.2\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
            for i in first..first + n {
                l += &format!("{}#EXTINF:0.2,\n{i}.ts\n", if i % 4 == 2 { "#EXT-X-DISCONTINUITY\n" } else { "" });
            }
            l
        };
        (0..20).for_each(|i| server.put(&format!("/{i}.ts"), bytes(i, 1000)));
        server.put("/a.m3u8", list(1, 5));
        let f = open(&server);
        f.go(0.0);
        // It starts with 3; the break at 2 leaves the list next.
        let first = f.next().unwrap().unwrap();
        let mut b = vec![0; 3000];
        assert_eq!(first.chain.read_at(&mut b, 0).unwrap(), 3000);
        server.put("/a.m3u8", list(4, 6) + "#EXT-X-ENDLIST\n");
        assert_eq!(all(&first).unwrap(), [bytes(3, 1000), bytes(4, 1000), bytes(5, 1000)].concat());
        let second = f.next().unwrap().unwrap();
        assert_eq!(second.era, first.era + 1);
        assert_eq!(all(&second).unwrap(), (6..10).flat_map(|i| bytes(i, 1000)).collect::<Vec<_>>());
        assert!(f.next().unwrap().is_none());
    }

    #[test]
    fn a_slow_network_gets_a_lower_quality() {
        let _turn = TURN.lock().unwrap();
        let server = Server::new(0, Way::default());
        for (name, len) in [("low", 20_000), ("high", 200_000)] {
            let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n".to_string();
            for i in 0..8 {
                server.put(&format!("/{name}{i}.ts"), bytes(i, len));
                list += &format!("#EXTINF:1,\n{name}{i}.ts\n");
            }
            server.put(&format!("/{name}.m3u8"), list + "#EXT-X-ENDLIST\n");
        }
        SPEED.store(0, Ordering::Relaxed);
        // 1.6 Mbit/s is what the better one takes, and a fifth of that comes.
        server.set_rate(30_000);
        let variants = || vec![variant(&server, "/high.m3u8", 1_600_000), variant(&server, "/low.m3u8", 160_000)];
        let f = Feed::open(&Arc::default(), variants(), None).unwrap();
        f.go(0.0);
        let first = f.next().unwrap().unwrap();
        // The first piece was not even loaded to its end.
        let had = all(&first).unwrap();
        assert!(had.len() < 200_000 && bytes(0, 200_000).starts_with(&had), "{}", had.len());
        server.set_rate(0);
        let second = f.next().unwrap().unwrap();
        assert_eq!(second.start, 0.0);
        assert!(all(&second).unwrap() == (0..8).flat_map(|i| bytes(i, 20_000)).collect::<Vec<_>>());
        // The next video starts with that at once.
        let f = Feed::open(&Arc::default(), variants(), None).unwrap();
        f.go(3.0);
        let n = f.next().unwrap().unwrap();
        assert!(n.start == 3.0 && all(&n).unwrap().starts_with(&bytes(3, 20_000)));
        SPEED.store(0, Ordering::Relaxed);
    }

    #[test]
    fn missing_pieces_are_left_out_unless_all_are() {
        let server = Server::new(0, Way::default());
        let list: String = (0..8).map(|i| format!("#EXTINF:4,\n{i}.ts\n")).collect();
        server.put("/a.m3u8", format!("#EXTM3U\n{list}#EXT-X-ENDLIST\n"));
        for i in [0, 2, 3] {
            server.put(&format!("/{i}.ts"), bytes(i, 1000));
        }
        let f = open(&server);
        f.go(0.0);
        assert!(all(&f.next().unwrap().unwrap()).unwrap() == bytes(0, 1000));
        let n = f.next().unwrap().unwrap();
        assert!(n.start == 8.0 && all(&n).unwrap() == [bytes(2, 1000), bytes(3, 1000)].concat());
        assert!(f.next().is_err());
        assert_eq!(f.broken().as_deref(), Some("pieces are missing"));
        // Someone has put them there since.
        server.put("/4.ts", bytes(4, 1000));
        server.set_gone(true);
        f.go(16.0);
        assert!(f.next().is_err() && f.broken().is_some());
        server.set_gone(false);
        f.go(16.0);
        assert!(f.next().unwrap().is_some_and(|n| n.start == 16.0));
    }
}
