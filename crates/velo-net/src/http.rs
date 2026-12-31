//! As much of HTTP/1.1 as reading a file takes. It is written here because a
//! player needs what clients for programs seldom offer: a limit for the
//! silence between two pieces of a long answer, and a way to end a request at
//! once from outside, as when someone seeks.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use rustls_platform_verifier::ConfigVerifierExt;

use crate::Url;

/// For each address of a host, of which some may not be reachable.
const CONNECT: Duration = Duration::from_secs(5);
/// The longest silence.
const SILENCE: Duration = Duration::from_secs(12);
/// Who waits looks this often whether it is still wanted: on Windows closing a
/// connection does not wake whoever reads from it.
const LOOK: Duration = Duration::from_millis(250);
/// Connections kept for the next request.
const IDLE: usize = 4;
const REDIRECTS: usize = 8;
/// More than this is no head of an answer.
const HEAD: usize = 64 << 10;

fn failed(why: impl Into<String>) -> io::Error {
    io::Error::other(why.into())
}

/// Ends a request from outside, whatever it is waiting for.
#[derive(Default)]
pub struct Line(Arc<Hold>);

/// What a line and the connection that it goes over have in common.
#[derive(Default)]
struct Hold {
    cut: AtomicBool,
    over: Mutex<Option<TcpStream>>,
}

impl Hold {
    fn is_cut(&self) -> bool {
        self.cut.load(Ordering::SeqCst)
    }
}

impl Line {
    pub fn cut(&self) {
        let mut over = self.0.over.lock().unwrap();
        self.0.cut.store(true, Ordering::SeqCst);
        if let Some(s) = over.take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// The request goes over `to` from now on.
    fn is_on(&self, to: &mut Connection) -> io::Result<()> {
        let mut over = self.0.over.lock().unwrap();
        if self.0.is_cut() {
            return Err(failed("ended"));
        }
        *over = Some(to.socket().try_clone()?);
        to.line = Some(self.0.clone());
        Ok(())
    }
}

/// Waits for what `read` waits for, unless the `line` has been cut meanwhile.
fn patiently<T>(line: &Option<Arc<Hold>>, mut read: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let began = Instant::now();
    loop {
        match read() {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            // Nothing has come for a moment, which each system says in its own way.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if line.as_ref().is_some_and(|l| l.is_cut()) {
                    return Err(failed("ended"));
                }
                if began.elapsed() >= SILENCE {
                    return Err(ErrorKind::TimedOut.into());
                }
            }
            got => return got,
        }
    }
}

enum Io {
    Plain(TcpStream),
    Secure(Box<StreamOwned<ClientConnection, TcpStream>>),
}

/// A connection, and what came over it that is not used yet.
struct Connection {
    to: Url,
    io: Io,
    buf: Vec<u8>,
    at: usize,
    /// It has answered a request before, so that it may have been closed since.
    used: bool,
    /// The request it is used for.
    line: Option<Arc<Hold>>,
}

impl Connection {
    fn open(to: &Url) -> io::Result<Self> {
        let addresses: Vec<SocketAddr> = (to.host.as_str(), to.port).to_socket_addrs()?.collect();
        // One of each kind in turn: often only one of the two gets anywhere.
        let (v6, v4): (Vec<_>, Vec<_>) = addresses.iter().partition(|a| a.is_ipv6());
        let turns = (0..v4.len().max(v6.len())).flat_map(|i| [v4.get(i), v6.get(i)]).flatten();
        let mut last = failed("no address");
        for address in turns {
            match TcpStream::connect_timeout(address, CONNECT) {
                Ok(s) => return Self::over(s, to),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn over(s: TcpStream, to: &Url) -> io::Result<Self> {
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(LOOK))?;
        s.set_write_timeout(Some(SILENCE))?;
        let io = if to.secure {
            let name = match to.host.parse::<IpAddr>() {
                Ok(ip) => ServerName::IpAddress(ip.into()),
                Err(_) => ServerName::try_from(to.host.clone()).map_err(|e| failed(e.to_string()))?,
            };
            let c = ClientConnection::new(trust()?, name).map_err(|e| failed(e.to_string()))?;
            Io::Secure(Box::new(StreamOwned::new(c, s)))
        } else {
            Io::Plain(s)
        };
        Ok(Self { to: to.clone(), io, buf: Vec::new(), at: 0, used: false, line: None })
    }

    fn socket(&self) -> &TcpStream {
        match &self.io {
            Io::Plain(s) => s,
            Io::Secure(s) => &s.sock,
        }
    }

    fn send(&mut self, b: &[u8]) -> io::Result<()> {
        match &mut self.io {
            Io::Plain(s) => s.write_all(b),
            Io::Secure(s) => {
                while s.conn.is_handshaking() {
                    patiently(&self.line, || s.conn.complete_io(&mut s.sock))?;
                }
                s.write_all(b).and_then(|_| s.flush())
            }
        }
    }

    fn receive(&mut self, to: &mut [u8]) -> io::Result<usize> {
        patiently(&self.line, || match &mut self.io {
            Io::Plain(s) => s.read(to),
            Io::Secure(s) => s.read(to),
        })
    }

    /// First what is held, then what comes.
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let held = &self.buf[self.at..];
        if held.is_empty() {
            return self.receive(to);
        }
        let n = held.len().min(to.len());
        to[..n].copy_from_slice(&held[..n]);
        self.at += n;
        Ok(n)
    }

    /// The next line, without its end.
    fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(n) = self.buf[self.at..].iter().position(|b| *b == b'\n') {
                let line = &self.buf[self.at..self.at + n];
                let text = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned();
                self.at += n + 1;
                return Ok(text);
            }
            if self.buf.len() - self.at > HEAD {
                return Err(failed("this is no answer of a web server"));
            }
            self.buf.drain(..self.at);
            self.at = 0;
            let mut more = [0; 4096];
            match self.receive(&mut more)? {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                n => self.buf.extend(&more[..n]),
            }
        }
    }
}

/// How to tell which servers are what they say, as the system does.
fn trust() -> io::Result<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Result<Arc<ClientConfig>, String>> = OnceLock::new();
    let made = CONFIG.get_or_init(|| {
        // The other choice withstands computers that are still to be built, but
        // is several times larger, and nobody will keep a film for them.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        ClientConfig::with_platform_verifier().map(Arc::new).map_err(|e| e.to_string())
    });
    made.clone().map_err(failed)
}

/// How the end of an answer is known.
enum Left {
    Bytes(u64),
    /// In the piece that is being read; the next one says its length first.
    Chunk(u64),
    /// Up to the end of the connection.
    Everything,
}

pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    /// Where it came from in the end.
    pub url: Url,
    left: Left,
    connection: Option<Connection>,
    /// The connection stays open afterwards.
    keep: bool,
    client: Arc<Client>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// First byte and length of the whole file, if this is a part of it.
    pub fn range(&self) -> Option<(u64, Option<u64>)> {
        let r = self.header("content-range")?.trim();
        let (part, whole) = r.get(5..).filter(|_| r[..5].eq_ignore_ascii_case("bytes"))?.trim().split_once('/')?;
        Some((part.split_once('-')?.0.trim().parse().ok()?, whole.trim().parse().ok()))
    }

    /// Bytes that are still to come, if that is known.
    pub fn len(&self) -> Option<u64> {
        match self.left {
            Left::Bytes(n) => Some(n),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// It has come to its end; the connection can take the next request.
    fn end(&mut self) {
        let keep = self.keep && !matches!(self.left, Left::Everything);
        if let Some(c) = self.connection.take().filter(|_| keep) {
            self.client.put_back(c);
        }
        self.left = Left::Bytes(0);
    }
}

impl Read for Response {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        let Some(c) = self.connection.as_mut().filter(|_| !to.is_empty()) else { return Ok(0) };
        if let Left::Chunk(0) = self.left {
            let line = c.line()?;
            let digits = line.split(';').next().unwrap_or_default().trim();
            let n = u64::from_str_radix(digits, 16).map_err(|_| failed("damaged answer"))?;
            if n == 0 {
                while !c.line()?.is_empty() {}
                self.end();
                return Ok(0);
            }
            self.left = Left::Chunk(n);
        }
        let most = match self.left {
            Left::Bytes(n) | Left::Chunk(n) => n.min(to.len() as u64) as usize,
            Left::Everything => to.len(),
        };
        let n = match c.read(&mut to[..most]) {
            // Many servers just hang up on a secure connection.
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => 0,
            got => got?,
        };
        match &mut self.left {
            Left::Everything if n == 0 => self.end(),
            Left::Everything => {}
            _ if n == 0 => return Err(ErrorKind::UnexpectedEof.into()),
            Left::Bytes(left) => {
                *left -= n as u64;
                if *left == 0 {
                    self.end();
                }
            }
            Left::Chunk(left) => {
                *left -= n as u64;
                if *left == 0 && !c.line()?.is_empty() {
                    return Err(failed("damaged answer"));
                }
            }
        }
        Ok(n)
    }
}

/// Asks for files, over connections that are used again.
#[derive(Default)]
pub struct Client {
    idle: Mutex<Vec<Connection>>,
}

impl Client {
    fn put_back(&self, mut c: Connection) {
        c.used = true;
        // The next request must not end with the one before.
        if let Some(line) = c.line.take() {
            let mut over = line.over.lock().unwrap();
            if line.is_cut() {
                return;
            }
            *over = None;
        }
        let mut idle = self.idle.lock().unwrap();
        idle.push(c);
        if idle.len() > IDLE {
            idle.remove(0);
        }
    }

    fn take(&self, to: &Url) -> Option<Connection> {
        let mut idle = self.idle.lock().unwrap();
        let i = idle.iter().rposition(|c| c.to.is_near(to))?;
        Some(idle.remove(i))
    }

    /// Asks for what is at `url`, or for a part of it (first byte, and last
    /// one if there is to be an end). Goes where the server sends it to.
    pub fn get(self: &Arc<Self>, url: &Url, part: Option<(u64, Option<u64>)>, line: &Line) -> io::Result<Response> {
        let mut url = url.clone();
        for _ in 0..REDIRECTS {
            let r = self.ask(&url, part, line)?;
            let on = matches!(r.status, 301 | 302 | 303 | 307 | 308);
            let Some(to) = r.header("location").filter(|_| on) else { return Ok(r) };
            let mut to = url.join(to).ok_or_else(|| failed(format!("bad address: {to}")))?;
            if to.user.is_none() && to.is_near(&url) {
                to.user = url.user.take();
            }
            log::debug!("{url} is at {to}");
            url = to;
        }
        Err(failed("the server sends in circles"))
    }

    /// One request and the head of its answer.
    fn ask(self: &Arc<Self>, url: &Url, part: Option<(u64, Option<u64>)>, line: &Line) -> io::Result<Response> {
        let mut request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Velo/{}\r\nAccept: */*\r\nAccept-Encoding: identity\r\n",
            url.path,
            url.place(),
            env!("CARGO_PKG_VERSION")
        );
        if let Some((from, to)) = part {
            request += &format!("Range: bytes={from}-{}\r\n", to.map(|t| t.to_string()).unwrap_or_default());
        }
        if let Some(user) = &url.user {
            request += &format!("Authorization: Basic {}\r\n", base64(user.as_bytes()));
        }
        request += "\r\n";
        loop {
            let mut c = match self.take(url) {
                Some(c) => c,
                None => Connection::open(url)?,
            };
            line.is_on(&mut c)?;
            let head = c.send(request.as_bytes()).and_then(|_| head(&mut c));
            let (status, headers) = match head {
                Ok(h) => h,
                // It was closed while nobody used it.
                Err(_) if c.used && !line.0.is_cut() => continue,
                Err(e) => return Err(e),
            };
            let mut r = Response {
                status,
                headers,
                url: url.clone(),
                left: Left::Everything,
                connection: Some(c),
                keep: true,
                client: self.clone(),
            };
            let says = |r: &Response, name, what: &str| {
                r.header(name).is_some_and(|v| v.split(',').any(|v| v.trim().eq_ignore_ascii_case(what)))
            };
            r.keep = !says(&r, "connection", "close");
            if says(&r, "transfer-encoding", "chunked") {
                r.left = Left::Chunk(0);
            } else if let Some(n) = r.header("content-length").and_then(|v| v.trim().parse().ok()) {
                r.left = Left::Bytes(n);
            }
            if matches!(status, 204 | 304) || r.is_empty() {
                r.left = Left::Bytes(0);
                r.end();
            }
            return Ok(r);
        }
    }
}

type Head = (u16, Vec<(String, String)>);

fn head(c: &mut Connection) -> io::Result<Head> {
    loop {
        let first = c.line()?;
        // Servers of internet radio call it something else.
        let status = first.strip_prefix("HTTP/").or(first.strip_prefix("ICY"));
        let status = status.and_then(|s| s.split_ascii_whitespace().find(|p| p.len() == 3 && !p.contains('.')));
        let status: u16 = status.and_then(|s| s.parse().ok()).ok_or_else(|| failed("this is no web server"))?;
        let mut headers = Vec::new();
        loop {
            let line = c.line()?;
            if line.is_empty() {
                break;
            }
            if headers.len() >= 200 {
                return Err(failed("damaged answer"));
            }
            if let Some((name, value)) = line.split_once(':') {
                headers.push((name.trim().to_string(), value.trim().to_string()));
            }
        }
        // The real answer is still to come after one of those.
        if !(100..200).contains(&status) {
            return Ok((status, headers));
        }
    }
}

fn base64(b: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for three in b.chunks(3) {
        let n = (0..3).fold(0u32, |n, i| n << 8 | *three.get(i).unwrap_or(&0) as u32);
        for i in 0..4 {
            let digit = DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char;
            out.push(if i <= three.len() { digit } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection belongs to the next request once an answer is complete.
    #[test]
    fn an_old_request_does_not_end_the_next_one() {
        use crate::testing::{Server, Way};
        let server = Server::new(0, Way::default());
        server.put("/small", [1; 1000]);
        server.put("/large", vec![2; 4 << 20]);
        let client = Arc::new(Client::default());
        let (old, new) = (Line::default(), Line::default());
        let mut body = Vec::new();
        client.get(&server.url("/small"), None, &old).unwrap().read_to_end(&mut body).unwrap();
        assert_eq!(body, [1; 1000]);
        let mut r = client.get(&server.url("/large"), None, &new).unwrap();
        assert!(r.connection.as_ref().unwrap().used);
        old.cut();
        body.clear();
        r.read_to_end(&mut body).unwrap();
        assert_eq!(body.len(), 4 << 20);
        // While it goes on it can be ended.
        let mut r = client.get(&server.url("/large"), None, &new).unwrap();
        new.cut();
        assert!(r.read_to_end(&mut body).is_err());
        assert!(client.get(&server.url("/small"), None, &new).is_err());
    }

    #[test]
    fn passwords_are_wrapped() {
        for (text, to) in [("", ""), ("a", "YQ=="), ("me", "bWU="), ("me:p@ss", "bWU6cEBzcw=="), ("abc", "YWJj")] {
            assert_eq!(base64(text.as_bytes()), to);
        }
    }
}
