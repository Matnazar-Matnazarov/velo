//! A web server for tests, with the bad manners of real ones.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::Url;

#[derive(Clone)]
pub struct Way {
    /// It can give a part of a file.
    pub parts: bool,
    /// It does not say how long the file is.
    pub chunked: bool,
    /// It hangs up after so many bytes of an answer.
    pub cut_after: Option<usize>,
    /// It answers for this part of the file, but sends nothing.
    pub silent: Range<usize>,
    /// The file is elsewhere.
    pub moved: bool,
}

impl Default for Way {
    fn default() -> Self {
        Self { parts: true, chunked: false, cut_after: None, silent: 0..0, moved: false }
    }
}

#[derive(Default)]
struct Counts {
    requests: AtomicUsize,
    connections: AtomicUsize,
    redirects: AtomicUsize,
    gone: AtomicBool,
}

pub struct Server {
    pub file: Arc<Vec<u8>>,
    port: u16,
    counts: Arc<Counts>,
}

impl Server {
    pub fn new(len: usize, way: Way) -> Self {
        Self::of((0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect(), way)
    }

    /// Offers `file` as `/film.bin`.
    pub fn of(file: Vec<u8>, way: Way) -> Self {
        let file = Arc::new(file);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (port, counts) = (listener.local_addr().unwrap().port(), Arc::new(Counts::default()));
        let (of, to) = (file.clone(), counts.clone());
        std::thread::spawn(move || {
            for s in listener.incoming().flatten() {
                to.connections.fetch_add(1, Ordering::SeqCst);
                let (file, counts, way) = (of.clone(), to.clone(), way.clone());
                std::thread::spawn(move || while serve(&s, &file, &counts, &way).is_some() {});
            }
        });
        Self { file, port, counts }
    }

    pub fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://127.0.0.1:{}{path}", self.port)).unwrap()
    }

    pub fn requests(&self) -> usize {
        self.counts.requests.load(Ordering::SeqCst)
    }

    pub fn connections(&self) -> usize {
        self.counts.connections.load(Ordering::SeqCst)
    }

    /// Hangs up on everybody, as when the network is gone, or no longer does.
    pub fn set_gone(&self, gone: bool) {
        self.counts.gone.store(gone, Ordering::SeqCst);
    }

    pub fn redirects(&self) -> usize {
        self.counts.redirects.load(Ordering::SeqCst)
    }
}

/// Answers one request; `None` when the connection is to be closed.
fn serve(s: &TcpStream, file: &[u8], counts: &Counts, way: &Way) -> Option<()> {
    let mut lines = BufReader::new(s).lines().map_while(Result::ok).take_while(|l| !l.is_empty());
    let first = lines.next()?;
    let path = first.split(' ').nth(1)?.to_string();
    let range = lines.filter_map(|l| l.strip_prefix("Range: bytes=").map(str::to_string)).last();
    let gone = || counts.gone.load(Ordering::SeqCst);
    if gone() {
        return None;
    }
    counts.requests.fetch_add(1, Ordering::SeqCst);
    let mut out = s;
    if way.moved && path == "/film.bin" {
        counts.redirects.fetch_add(1, Ordering::SeqCst);
        write!(out, "HTTP/1.1 302 Found\r\nLocation: here/it%20is\r\nContent-Length: 0\r\n\r\n").ok()?;
        return Some(());
    }
    if !matches!(path.as_str(), "/film.bin" | "/here/it%20is") {
        write!(out, "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnone").ok()?;
        return Some(());
    }
    let (from, to) = match range.filter(|_| way.parts).as_deref().and_then(|r| r.split_once('-')) {
        Some((from, to)) => {
            let from: usize = from.parse().ok()?;
            let to = to.parse().map_or(file.len(), |t: usize| t + 1).min(file.len());
            if from >= to {
                write!(out, "HTTP/1.1 416 No\r\nContent-Length: 0\r\n\r\n").ok()?;
                return Some(());
            }
            write!(out, "HTTP/1.1 206 Part\r\nContent-Range: bytes {from}-{}/{}\r\n", to - 1, file.len()).ok()?;
            (from, to)
        }
        None => {
            write!(out, "HTTP/1.1 200 OK\r\n").ok()?;
            (0, file.len())
        }
    };
    if way.chunked {
        write!(out, "Transfer-Encoding: chunked\r\n\r\n").ok()?;
    } else {
        write!(out, "Content-Length: {}\r\n\r\n", to - from).ok()?;
    }
    let mut sent = 0;
    for piece in file[from..to].chunks(10_000) {
        if way.silent.contains(&(from + sent)) {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
        if gone() || way.cut_after.is_some_and(|most| sent >= most) {
            return None;
        }
        if way.chunked {
            write!(out, "{:x};x=y\r\n", piece.len()).ok()?;
        }
        out.write_all(piece).ok()?;
        if way.chunked {
            write!(out, "\r\n").ok()?;
        }
        sent += piece.len();
    }
    if way.chunked {
        write!(out, "0\r\n\r\n").ok()?;
    }
    Some(())
}
