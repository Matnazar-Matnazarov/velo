//! Where the bytes of a video come from: a file, or a server.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use velo_core::Result;
use velo_net::{Client, Stream, Url};

/// Can be read from anywhere, by several at once.
#[derive(Clone)]
pub enum Source {
    File(Arc<File>),
    Net(Stream),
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
fn client() -> &'static Arc<Client> {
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
        }
    }

    /// Whether nobody can say where it ends, as with television.
    pub fn is_endless(&self) -> bool {
        matches!(self, Source::Net(s) if s.len().is_none())
    }

    pub fn stream(&self) -> Option<&Stream> {
        match self {
            Source::File(_) => None,
            Source::Net(s) => Some(s),
        }
    }

    /// Fills `buf` from `at` on, or as much of it as there is before the end.
    pub fn read_at(&self, buf: &mut [u8], at: u64) -> io::Result<usize> {
        let f = match self {
            Source::Net(s) => return s.read_at(buf, at),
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
