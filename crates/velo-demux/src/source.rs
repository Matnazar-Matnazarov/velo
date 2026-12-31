//! Where the bytes of a video come from: a file, or a server.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use velo_core::Result;
use velo_net::{Chain, Client, Feed, State, Stream, Url};

/// Can be read from anywhere, by several at once.
#[derive(Clone)]
pub enum Source {
    File(Arc<File>),
    Net(Stream),
    /// Pieces of a playlist, one after the other.
    Chain(Arc<Chain>),
}

/// What a video that comes over the network is loaded with.
#[derive(Clone)]
pub enum Net {
    File(Stream),
    /// The playlists that are played together.
    Pieces(Vec<Feed>),
}

impl Net {
    pub fn state(&self) -> State {
        match self {
            Net::File(s) => s.state(),
            // As good as the worst of them.
            Net::Pieces(f) => f.iter().map(Feed::state).fold(State { ahead: f64::MAX, full: true }, |a, b| State {
                ahead: a.ahead.min(b.ahead),
                full: a.full && b.full,
            }),
        }
    }

    /// Why loading was given up, if it was.
    pub fn broken(&self) -> Option<String> {
        match self {
            Net::File(s) => s.broken(),
            Net::Pieces(f) => f.iter().find_map(Feed::broken),
        }
    }

    /// Whoever reads gets an error at once, until `go_on` has been called as
    /// many times.
    pub fn stop(&self) {
        match self {
            Net::File(s) => s.stop(),
            Net::Pieces(f) => f.iter().for_each(Feed::stop),
        }
    }

    pub fn go_on(&self) {
        match self {
            Net::File(s) => s.go_on(),
            Net::Pieces(f) => f.iter().for_each(Feed::go_on),
        }
    }

    pub fn is_stopped(&self) -> bool {
        match self {
            Net::File(s) => s.is_stopped(),
            Net::Pieces(f) => f.iter().any(Feed::is_stopped),
        }
    }

    /// There is only what is sent now.
    pub fn is_live(&self) -> bool {
        match self {
            Net::File(s) => s.len().is_none() && !s.can_jump(),
            Net::Pieces(f) => f.iter().any(Feed::is_live),
        }
    }
}

impl From<File> for Source {
    fn from(f: File) -> Self {
        Source::File(Arc::new(f))
    }
}

/// The address that `path` is, if it is one.
pub fn address(path: &Path) -> Option<Url> {
    path.to_str().filter(|p| Url::is_one(p)).and_then(Url::parse)
}

/// The one for all requests, so that connections are used again.
pub(crate) fn client() -> &'static Arc<Client> {
    static CLIENT: OnceLock<Arc<Client>> = OnceLock::new();
    CLIENT.get_or_init(Arc::default)
}

impl Source {
    /// Opens a file, or asks the server if `path` is an address.
    pub fn open(path: &Path) -> Result<Self> {
        Ok(match address(path) {
            Some(url) => Source::Net(Stream::open(client(), &url)?),
            None => File::open(path)?.into(),
        })
    }

    /// Bytes in it now. A file may still grow, as while it is downloaded. What
    /// has no end that is known is taken for longer than anything.
    pub fn size(&self) -> io::Result<u64> {
        match self {
            Source::File(f) => Ok(f.metadata()?.len()),
            Source::Net(s) => Ok(s.len().unwrap_or(u64::MAX)),
            Source::Chain(_) => Ok(u64::MAX),
        }
    }

    /// Whether nobody can say where it ends, as with television.
    pub fn is_endless(&self) -> bool {
        match self {
            Source::File(_) => false,
            Source::Net(s) => s.len().is_none(),
            Source::Chain(_) => true,
        }
    }

    /// Whether what cannot be read is the fault of the network.
    pub fn is_remote(&self) -> bool {
        !matches!(self, Source::File(_))
    }

    pub fn stream(&self) -> Option<&Stream> {
        match self {
            Source::Net(s) => Some(s),
            _ => None,
        }
    }

    /// Fills `buf` from `at` on, or as much of it as there is before the end.
    pub fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        let f = match self {
            Source::Net(s) => return s.read_at(buf, at),
            Source::Chain(c) => return c.read_at(buf, at),
            Source::File(f) => f,
        };
        let mut n = 0;
        while n < buf.len() {
            match read_some(f, &mut buf[n..], at + n as u64) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(n)
    }

    /// Fills `buf` from `at` on.
    pub fn read_exact_at(&self, buf: &mut [u8], at: u64) -> io::Result<()> {
        if self.read_at(buf, at)? == buf.len() { Ok(()) } else { Err(ErrorKind::UnexpectedEof.into()) }
    }
}

#[cfg(unix)]
fn read_some(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, buf, at)
}

/// This moves the file's own position, which nothing relies on.
#[cfg(windows)]
fn read_some(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, buf, at)
}
