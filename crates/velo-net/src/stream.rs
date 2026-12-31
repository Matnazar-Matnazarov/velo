//! A file on the network that can be read anywhere, like one on the disk.
//!
//! What is read next is mostly what comes next, so it is loaded ahead of time,
//! by up to three requests at once: files exist that have their sound far from
//! their pictures. Each has a thread, which is nearly always asleep.

use std::collections::HashMap;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::http::{Client, Line, Response};
use crate::url::Url;

/// What is held is held in pieces of this size.
const BLOCK: u64 = 256 << 10;
const LANES: usize = 3;
/// So far ahead of a request it is quicker to wait than to ask anew.
const NEAR: u64 = 1 << 20;
/// Bytes asked for at first, and at most. A connection whose answer has come to
/// its end can be used again, which a jump is quicker with.
const FIRST: u64 = 1 << 20;
const MOST: u64 = 16 << 20;
/// What has been read is kept for a jump back.
const BEHIND: u64 = 16 << 20;
/// Seconds loaded ahead, and the limits for it in bytes.
const AHEAD: u64 = 20;
const LEAST_AHEAD: u64 = 4 << 20;
const MOST_AHEAD: u64 = 32 << 20;
/// Someone who has read elsewhere for so long will not come back here.
const LEFT: Duration = Duration::from_secs(15);
/// Pauses before each new try after a request that failed. The network may
/// need a while, as after a change of the access point.
#[cfg(not(any(test, feature = "testing")))]
pub(crate) const PAUSES: [u64; 14] = [0, 300, 1000, 2000, 2000, 2000, 2000, 2000, 2000, 2000, 2000, 2000, 2000, 2000];
#[cfg(any(test, feature = "testing"))]
pub(crate) const PAUSES: [u64; 4] = [0, 10, 20, 50];

struct Block {
    /// Where in the block `data` begins: requests start anywhere.
    from: usize,
    data: Vec<u8>,
    used: u64,
}

/// One request after the other, each going on where the last one ended.
#[derive(Default)]
struct Lane {
    /// Which thread works for it: older ones end when they see another number.
    id: u64,
    /// Where it began, and what comes next.
    from: u64,
    at: u64,
    /// How far what it loaded has been read.
    reader: u64,
    used: u64,
    read: Option<Instant>,
    failed: Option<io::Error>,
    line: Arc<Line>,
}

impl Lane {
    fn is_on(&self) -> bool {
        self.id != 0
    }

    /// Whether nobody has read here for long, while others were at `last`.
    fn is_left(&self, last: Option<Instant>) -> bool {
        self.read.zip(last).is_some_and(|(read, last)| last - read > LEFT)
    }
}

#[derive(Default)]
struct Held {
    blocks: HashMap<u64, Block>,
    lanes: [Lane; LANES],
    /// Counts what happens, to tell what was used last.
    now: u64,
    /// `None` while the end is not known.
    len: Option<u64>,
    ahead: u64,
    /// Bytes used in a second, or what is likely.
    rate: u64,
    /// Someone wants the reader to give up; more than one may.
    stops: u32,
    /// Why nothing more comes. There is no use in trying again for everything
    /// that is asked for.
    broken: Option<(io::ErrorKind, String)>,
    closed: bool,
}

impl Held {
    /// Copies what is there from `at` on.
    fn copy(&mut self, to: &mut [u8], at: u64) -> usize {
        let mut n = 0;
        while n < to.len() {
            let here = at + n as u64;
            let Some(b) = self.blocks.get_mut(&(here / BLOCK)) else { break };
            b.used = self.now;
            let skip = ((here % BLOCK) as usize).checked_sub(b.from);
            let Some(data) = skip.and_then(|s| b.data.get(s..)).filter(|d| !d.is_empty()) else { break };
            let k = data.len().min(to.len() - n);
            to[n..n + k].copy_from_slice(&data[..k]);
            n += k;
        }
        n
    }

    /// Takes in what came for `at`.
    fn put(&mut self, mut data: &[u8], mut at: u64) {
        while !data.is_empty() {
            let (i, start) = (at / BLOCK, (at % BLOCK) as usize);
            let k = data.len().min(BLOCK as usize - start);
            if !self.blocks.contains_key(&i) {
                self.make_room();
            }
            let b = self.blocks.entry(i).or_insert_with(|| Block { from: start, data: Vec::new(), used: 0 });
            b.used = self.now;
            // Another request may have brought some of it.
            let end = b.from + b.data.len();
            if start < b.from || start > end {
                b.from = start;
                b.data.clear();
                b.data.extend(&data[..k]);
            } else if start + k > end {
                b.data.extend(&data[end - start..k]);
            }
            data = &data[k..];
            at += k as u64;
        }
    }

    /// Lets go of what was read longest ago, but of nothing that is loaded for
    /// someone to read.
    fn make_room(&mut self) {
        let last = self.last_read();
        let lanes: Vec<_> = self.lanes.iter().filter(|l| l.is_on() && !l.is_left(last)).collect();
        let wanted = |i: u64| lanes.iter().any(|l| (l.reader.min(l.at) / BLOCK..=l.at / BLOCK).contains(&i));
        let mut old: Vec<(u64, u64)> =
            self.blocks.iter().filter(|(i, _)| !wanted(**i)).map(|(i, b)| (b.used, *i)).collect();
        if old.len() as u64 * BLOCK > BEHIND {
            old.sort_unstable();
            for (_, i) in &old[..old.len() - (BEHIND / BLOCK) as usize] {
                self.blocks.remove(i);
            }
        }
    }

    fn last_read(&self) -> Option<Instant> {
        self.lanes.iter().filter_map(|l| l.read).max()
    }

    /// The request that is about to bring `at`.
    fn lane_for(&self, at: u64, patient: bool) -> Option<usize> {
        let fits = |l: &Lane| l.is_on() && l.at <= at && (patient || at - l.at <= NEAR);
        (0..LANES).filter(|&i| fits(&self.lanes[i])).max_by_key(|&i| self.lanes[i].at)
    }

    /// Tells the request that loads ahead of `at` that this has been read.
    fn follow(&mut self, at: u64) {
        let now = self.now;
        let near = self.lanes.iter_mut().filter(|l| l.is_on() && l.from <= at && at <= l.at + NEAR);
        if let Some(l) = near.min_by_key(|l| l.at.abs_diff(at)) {
            (l.reader, l.used, l.read) = (at, now, Some(Instant::now()));
        }
    }
}

struct Shared {
    client: Arc<Client>,
    url: Url,
    /// Where the server sent the last request to.
    moved: Mutex<Option<Url>>,
    /// The server can give parts of it.
    parts: bool,
    held: Mutex<Held>,
    changed: Condvar,
}

/// How loading goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State {
    /// Seconds loaded ahead of what was read last.
    pub ahead: f64,
    /// No more will be loaded before something is read.
    pub full: bool,
}

/// Cheap to clone. Loading ends when the last one is gone.
#[derive(Clone)]
pub struct Stream(Arc<Handle>);

struct Handle(Arc<Shared>);

impl Drop for Handle {
    fn drop(&mut self) {
        let mut h = self.0.held.lock().unwrap();
        h.closed = true;
        h.lanes.iter().for_each(|l| l.line.cut());
        h.blocks.clear();
        self.0.changed.notify_all();
    }
}

/// What a server says when it does not give what was asked for.
pub(crate) fn refusal(status: u16) -> io::Error {
    let kind = match status {
        401 | 403 => io::ErrorKind::PermissionDenied,
        404 | 410 => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, format!("HTTP {status}"))
}

/// Whether it may go better the next time.
pub(crate) fn is_hopeless(status: u16) -> bool {
    (400..500).contains(&status) && !matches!(status, 408 | 425 | 429)
}

impl Stream {
    /// Asks for what is at `url`; returns when the server has answered.
    pub fn open(client: &Arc<Client>, url: &Url) -> io::Result<Stream> {
        let line = Arc::new(Line::default());
        let mut r = client.get(url, Some((0, Some(FIRST - 1))), &line)?;
        let endless = r.status == 206 && r.range().is_none_or(|p| p.1.is_none());
        if r.status == 416 || endless {
            // It has no first byte, or no last one that could be named.
            r = client.get(url, None, &line)?;
        }
        if !matches!(r.status, 200 | 206) {
            return Err(refusal(r.status));
        }
        let len = if r.status == 206 { r.range().and_then(|p| p.1) } else { r.len() };
        log::info!(
            "{}: {} from {}",
            url.name(),
            len.map_or("no end known".into(), |l| format!("{l} bytes")),
            r.url.host
        );
        let shared = Arc::new(Shared {
            client: client.clone(),
            url: url.clone(),
            moved: Mutex::new(Some(r.url.clone())),
            parts: r.status == 206,
            held: Mutex::new(Held { len, ahead: LEAST_AHEAD, rate: 256 << 10, now: 1, ..Default::default() }),
            changed: Condvar::new(),
        });
        let stream = Stream(Arc::new(Handle(shared)));
        stream.start(&mut stream.lock(), 0, 0, FIRST, Some((r, line)));
        Ok(stream)
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.0.held.lock().unwrap()
    }

    /// Bytes in all, if the server knows.
    pub fn len(&self) -> Option<u64> {
        self.lock().len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Whether it can be read from anywhere.
    pub fn can_jump(&self) -> bool {
        self.0.0.parts
    }

    /// Bytes that are used in a second: how much is loaded ahead depends on it.
    pub fn set_rate(&self, rate: u64) {
        let mut h = self.lock();
        h.rate = rate.max(1);
        h.ahead = rate.saturating_mul(AHEAD).clamp(LEAST_AHEAD, MOST_AHEAD);
        drop(h);
        self.0.0.changed.notify_all();
    }

    pub fn state(&self) -> State {
        let h = self.lock();
        let l = h.lanes.iter().filter(|l| l.is_on()).max_by_key(|l| l.used);
        let ahead = l.map_or(0, |l| l.at.saturating_sub(l.reader));
        let whole = l.is_none_or(|l| h.len.is_some_and(|len| l.at >= len));
        State { ahead: ahead as f64 / h.rate as f64, full: whole || ahead >= h.ahead }
    }

    /// The address that was asked for.
    pub fn address(&self) -> Url {
        self.0.0.url.clone()
    }

    /// Where it is, after all that the server said about that.
    pub fn url(&self) -> Url {
        let moved = self.0.0.moved.lock().unwrap().clone();
        moved.unwrap_or_else(|| self.0.0.url.clone())
    }

    /// Why loading was given up. It is taken up again by `go_on`.
    pub fn broken(&self) -> Option<String> {
        self.lock().broken.as_ref().map(|b| b.1.clone())
    }

    /// Whoever reads gets an error at once, until `go_on` has been called as
    /// many times.
    pub fn stop(&self) {
        self.lock().stops += 1;
        self.0.0.changed.notify_all();
    }

    pub fn go_on(&self) {
        let mut h = self.lock();
        h.stops = h.stops.saturating_sub(1);
        h.broken = None;
    }

    pub fn is_stopped(&self) -> bool {
        self.lock().stops > 0
    }

    /// Fills `to` with what is at `at`, or as much as there is before the end.
    pub fn read_at(&self, to: &mut [u8], at: u64) -> io::Result<usize> {
        let mut n = 0;
        let mut h = self.lock();
        let done = loop {
            if h.stops > 0 || h.closed {
                break Err(io::Error::other("stopped"));
            }
            h.now += 1;
            n += h.copy(&mut to[n..], at + n as u64);
            let here = at + n as u64;
            h.follow(here);
            if n == to.len() || h.len.is_some_and(|len| here >= len) {
                break Ok(n);
            }
            if let Some((kind, why)) = &h.broken {
                break Err(io::Error::new(*kind, why.clone()));
            }
            let shared = &self.0.0;
            match h.lane_for(here, !shared.parts) {
                Some(i) => {
                    if let Some(e) = h.lanes[i].failed.take() {
                        h.lanes[i].id = 0;
                        h.broken = Some((e.kind(), e.to_string()));
                        break Err(e);
                    }
                }
                None if !shared.parts && h.len.is_none() => break Err(io::Error::other("this stream cannot go back")),
                None => {
                    let i = (0..LANES).min_by_key(|&i| if h.lanes[i].is_on() { h.lanes[i].used } else { 0 });
                    self.start(&mut h, i.unwrap_or(0), here, (to.len() - n) as u64, None);
                }
            }
            shared.changed.notify_all();
            h = shared.changed.wait(h).unwrap();
        };
        drop(h);
        // There may be room again.
        self.0.0.changed.notify_all();
        done
    }

    /// Has a thread load what comes from `at` on, of which `wanted` bytes are
    /// waited for. `first` is an answer that is there already.
    fn start(&self, h: &mut Held, i: usize, at: u64, wanted: u64, first: Option<(Response, Arc<Line>)>) {
        h.now += 1;
        let (first, line) = match first {
            Some((r, line)) => (Some(r), line),
            None => (None, Arc::default()),
        };
        let old = std::mem::replace(
            &mut h.lanes[i],
            Lane {
                id: h.now,
                from: at,
                at,
                reader: at,
                used: h.now,
                read: Some(Instant::now()),
                failed: None,
                line: line.clone(),
            },
        );
        old.line.cut();
        let fetch =
            Fetch { shared: self.0.0.clone(), lane: i, id: h.now, at, line, answer: first, size: wanted.max(FIRST) };
        let made = std::thread::Builder::new().name("velo-net".into()).stack_size(256 << 10).spawn(move || fetch.run());
        if let Err(e) = made {
            h.lanes[i].failed = Some(e);
        }
    }
}

/// The work of one thread.
struct Fetch {
    shared: Arc<Shared>,
    lane: usize,
    id: u64,
    at: u64,
    line: Arc<Line>,
    answer: Option<Response>,
    /// Bytes to ask for next.
    size: u64,
}

/// Nobody needs this any more.
struct Over;

impl Fetch {
    fn lock(&self) -> Result<MutexGuard<'_, Held>, Over> {
        let h = self.shared.held.lock().unwrap();
        if h.closed || h.lanes[self.lane].id != self.id { Err(Over) } else { Ok(h) }
    }

    fn run(mut self) {
        let _ = self.work();
    }

    fn work(&mut self) -> Result<(), Over> {
        let mut buf = vec![0; 32 << 10];
        let mut tries = 0;
        loop {
            self.wait_for_room()?;
            let got = match self.answer.as_mut() {
                Some(r) => r.read(&mut buf).map_err(|e| (e, false)),
                None => match self.ask() {
                    Ok(r) => {
                        self.answer = Some(r);
                        continue;
                    }
                    Err(e) => Err(e),
                },
            };
            match got {
                Ok(0) => {
                    self.answer = None;
                    self.size = (self.size * 2).min(MOST);
                    let mut h = self.lock()?;
                    // Without a length this was all there is.
                    if h.len.is_none() {
                        h.len = Some(self.at);
                        self.shared.changed.notify_all();
                    }
                }
                Ok(n) => {
                    tries = 0;
                    let next = self.at + n as u64;
                    let mut h = self.lock()?;
                    h.now += 1;
                    h.put(&buf[..n], self.at);
                    h.lanes[self.lane].at = next;
                    drop(h);
                    self.shared.changed.notify_all();
                    self.at = next;
                }
                Err((e, hopeless)) => {
                    self.answer = None;
                    let h = self.lock()?;
                    log::warn!("{}: {e}", self.shared.url.name());
                    match PAUSES.get(tries).filter(|_| !hopeless) {
                        Some(ms) => self.sleep(h, Duration::from_millis(*ms))?,
                        None => {
                            let mut h = h;
                            h.lanes[self.lane].failed = Some(e);
                            self.shared.changed.notify_all();
                            return Err(Over);
                        }
                    }
                    tries += 1;
                }
            }
        }
    }

    /// Returns when there is something to load and room for it.
    fn wait_for_room(&self) -> Result<(), Over> {
        let mut h = self.lock()?;
        loop {
            let whole = h.len.is_some_and(|len| self.at >= len);
            let l = &h.lanes[self.lane];
            if !whole && self.at < l.reader + h.ahead && !l.is_left(h.last_read()) {
                return Ok(());
            }
            h = self.shared.changed.wait(h).unwrap();
            if h.closed || h.lanes[self.lane].id != self.id {
                return Err(Over);
            }
        }
    }

    fn sleep(&self, mut h: MutexGuard<'_, Held>, long: Duration) -> Result<(), Over> {
        let until = Instant::now() + long;
        while let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            h = self.shared.changed.wait_timeout(h, left).unwrap().0;
            if h.closed || h.lanes[self.lane].id != self.id {
                return Err(Over);
            }
        }
        Ok(())
    }

    /// Asks for the next part. An error comes with whether it is final.
    fn ask(&mut self) -> Result<Response, (io::Error, bool)> {
        let s = &self.shared;
        let len = s.held.lock().unwrap().len;
        let endless = !s.parts && len.is_none();
        let to = (self.at + self.size).min(len.unwrap_or(u64::MAX)) - 1;
        let part = s.parts.then_some((self.at, Some(to)));
        // Straight to where the last one was sent. Such places may expire.
        let moved = s.moved.lock().unwrap().take();
        let known = moved.is_some();
        let r = s.client.get(moved.as_ref().unwrap_or(&s.url), part, &self.line).map_err(|e| (e, false))?;
        let fits = match r.status {
            206 => r.range().is_some_and(|(from, _)| from == self.at),
            200 => true,
            _ => false,
        };
        if !fits {
            // Only what the first address says is final.
            return Err((refusal(r.status), !known && is_hopeless(r.status)));
        }
        *s.moved.lock().unwrap() = Some(r.url.clone());
        // It gives nothing but all of it: what comes before is passed over. A
        // stream without end goes on with what is sent now.
        if r.status == 200 && !endless {
            let mut before = r;
            let passed = io::copy(&mut (&mut before).take(self.at), &mut io::sink()).map_err(|e| (e, false))?;
            if passed < self.at {
                return Err((io::ErrorKind::UnexpectedEof.into(), true));
            }
            return Ok(before);
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Server, Way};

    fn open(server: &Server) -> Stream {
        Stream::open(&Arc::new(Client::default()), &server.url("/film.bin")).unwrap()
    }

    /// What `n` bytes at `at` are, checked against the file.
    fn check(s: &Stream, server: &Server, at: usize, n: usize) {
        let mut b = vec![0; n];
        let got = s.read_at(&mut b, at as u64).unwrap();
        let want = &server.file[at.min(server.file.len())..(at + n).min(server.file.len())];
        assert!(b[..got] == *want, "{n} bytes at {at}: {got}");
    }

    #[test]
    fn a_file_is_read_like_one_on_the_disk() {
        let server = Server::new(9_000_000, Way::default());
        let s = open(&server);
        assert_eq!((s.len(), s.can_jump()), (Some(9_000_000), true));
        for at in (0..9_000_000).step_by(300_000) {
            check(&s, &server, at, 300_000);
        }
        // One part after the other, each larger, over one connection.
        assert_eq!((server.requests(), server.connections()), (4, 1));
        for (at, n) in [(0, 10), (8_999_990, 100), (9_000_000, 5), (4_000_000, 1), (262_143, 2), (77, 3_000_000)] {
            check(&s, &server, at, n);
        }
    }

    #[test]
    fn two_places_are_read_in_turn_without_asking_every_time() {
        let server = Server::new(30_000_000, Way::default());
        let s = open(&server);
        for i in 0..100 {
            check(&s, &server, i * 40_000, 40_000);
            check(&s, &server, 20_000_000 + i * 10_000, 10_000);
        }
        assert!(server.requests() < 12, "{}", server.requests());
    }

    #[test]
    fn no_more_is_held_than_is_of_use() {
        let server = Server::new(120_000_000, Way::default());
        let s = open(&server);
        for at in (0..60_000_000).step_by(1_000_000) {
            check(&s, &server, at, 1_000_000);
        }
        std::thread::sleep(Duration::from_millis(100));
        let h = s.lock();
        let held: usize = h.blocks.values().map(|b| b.data.len()).sum();
        assert!(held < 24 << 20, "{held}");
        let l = h.lanes.iter().find(|l| l.is_on()).unwrap();
        assert!(l.at <= 60_000_000 + LEAST_AHEAD + (32 << 10), "{}", l.at);
    }

    #[test]
    fn a_connection_that_breaks_off_is_no_end() {
        let way = Way { cut_after: Some(700_000), ..Way::default() };
        let server = Server::new(5_000_000, way);
        let s = open(&server);
        for at in (0..5_000_000).step_by(100_000) {
            check(&s, &server, at, 100_000);
        }
    }

    #[test]
    fn servers_that_only_give_all_of_it() {
        for chunked in [false, true] {
            let server = Server::new(6_000_000, Way { parts: false, chunked, ..Way::default() });
            let s = open(&server);
            assert_eq!((s.len(), s.can_jump()), ((!chunked).then_some(6_000_000), false));
            check(&s, &server, 0, 1_000_000);
            check(&s, &server, 5_900_000, 200_000);
            assert_eq!(s.len(), Some(6_000_000));
            check(&s, &server, 100, 100);
        }
    }

    #[test]
    fn a_moved_file_and_one_that_is_not_there() {
        let server = Server::new(3_000_000, Way { moved: true, ..Way::default() });
        let s = open(&server);
        for at in (0..3_000_000).step_by(500_000) {
            check(&s, &server, at, 500_000);
        }
        assert_eq!(server.redirects(), 1);
        let e = Stream::open(&Arc::default(), &server.url("/nothing")).err().unwrap();
        assert_eq!(e.to_string(), "HTTP 404");
    }

    #[test]
    fn a_network_that_is_gone_is_told_at_once_the_second_time() {
        let server = Server::new(30_000_000, Way::default());
        let s = open(&server);
        check(&s, &server, 0, 100_000);
        server.set_gone(true);
        assert!(s.read_at(&mut [0; 10], 20_000_000).is_err());
        assert!(s.broken().is_some());
        // What is there is still given, and nothing else is tried.
        check(&s, &server, 50_000, 1000);
        let began = Instant::now();
        assert!(s.read_at(&mut [0; 10], 25_000_000).is_err());
        assert!(began.elapsed() < Duration::from_millis(20));
        server.set_gone(false);
        s.stop();
        s.go_on();
        check(&s, &server, 25_000_000, 100_000);
        assert!(s.broken().is_none());
    }

    /// Two readers all over the file, over connections that keep breaking.
    #[test]
    fn whatever_is_read_is_right() {
        let server = Arc::new(Server::new(20_000_000, Way { cut_after: Some(900_000), ..Way::default() }));
        let s = open(&server);
        let read = |mut seed: u64| {
            let (s, server) = (s.clone(), server.clone());
            std::thread::spawn(move || {
                let mut at = 0;
                for _ in 0..400 {
                    seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    let r = (seed >> 33) as usize;
                    let n = 1 + (r >> 8) % 90_000;
                    // Mostly on from there, as a film is read.
                    at = if r % 10 == 0 { r % 20_000_000 } else { at + n };
                    check(&s, &server, at, n);
                }
            })
        };
        for t in [read(1), read(2)] {
            t.join().unwrap();
        }
    }

    #[test]
    fn who_waits_can_be_stopped() {
        let server = Server::new(3_000_000, Way { silent: 500_000..3_000_000, ..Way::default() });
        let s = open(&server);
        let reader = s.clone();
        let t = std::thread::spawn(move || reader.read_at(&mut [0; 10], 600_000).unwrap_err().to_string());
        std::thread::sleep(Duration::from_millis(30));
        assert!(!t.is_finished());
        s.stop();
        assert_eq!(t.join().unwrap(), "stopped");
        assert!(s.read_at(&mut [0; 10], 0).is_err());
        s.go_on();
        check(&s, &server, 0, 10);
        // Its threads end with it, whatever they are waiting for.
        let shared = Arc::downgrade(&s.0.0);
        drop(s);
        let began = Instant::now();
        while shared.strong_count() > 0 {
            assert!(began.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
