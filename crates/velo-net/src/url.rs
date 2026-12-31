//! Addresses.

use std::fmt;

/// An `http` or `https` address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub secure: bool,
    /// Without the brackets of IPv6.
    pub host: String,
    pub port: u16,
    /// Path and query, as they are sent.
    pub path: String,
    /// `name:password`
    pub user: Option<String>,
}

impl Url {
    /// Whether `text` is meant as an address that can be opened here.
    pub fn is_one(text: &str) -> bool {
        scheme(text).is_some()
    }

    pub fn parse(text: &str) -> Option<Url> {
        let text = text.trim();
        let (secure, rest) = scheme(text)?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (place, path) = rest.split_at(end);
        let (user, place) = match place.rsplit_once('@') {
            Some((user, place)) => (Some(decoded(user)), place),
            None => (None, place),
        };
        let (host, port) = match place.strip_prefix('[') {
            Some(v6) => v6.split_once(']').map(|(host, port)| (host, port.strip_prefix(':')))?,
            None => place.split_once(':').map_or((place, None), |(host, port)| (host, Some(port))),
        };
        let port = match port.filter(|p| !p.is_empty()) {
            Some(p) => p.parse().ok()?,
            None if secure => 443,
            None => 80,
        };
        // Names with other letters have a form with these too.
        let fits = |c: char| c.is_ascii_alphanumeric() || "-._~:%".contains(c);
        if host.is_empty() || !host.chars().all(fits) {
            return None;
        }
        Some(Url { secure, host: host.to_ascii_lowercase(), port, path: sendable(path), user })
    }

    /// Where a link on this page goes.
    pub fn join(&self, to: &str) -> Option<Url> {
        let to = to.trim();
        if Self::is_one(to) {
            return Self::parse(to);
        }
        if let Some(rest) = to.strip_prefix("//") {
            return Self::parse(&format!("{}//{rest}", if self.secure { "https:" } else { "http:" }));
        }
        let page = self.path.split('?').next().unwrap_or_default();
        let path = if to.starts_with('/') {
            to.to_string()
        } else if to.starts_with('?') {
            format!("{page}{to}")
        } else {
            format!("{}{to}", &page[..page.rfind('/').map_or(0, |i| i + 1)])
        };
        Some(Url { path: sendable(&without_dots(&path)), ..self.clone() })
    }

    /// What a person would call it: the name of the file, or else the host.
    pub fn name(&self) -> String {
        let page = self.path.split('?').next().unwrap_or_default();
        // Every playlist is called one of these; its folder says more.
        const USUAL: [&str; 9] =
            ["", "index", "master", "playlist", "manifest", "main", "live", "chunklist", "prog_index"];
        let says_nothing = |n: &&str| {
            let stem = n.to_ascii_lowercase();
            stem.strip_suffix(".m3u8").is_some_and(|s| USUAL.contains(&s))
        };
        let last = page.rsplit('/').filter(|p| !p.is_empty()).find(|n| !says_nothing(n)).map(decoded);
        last.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| self.host.clone())
    }

    /// Host and port, as they are named in a request.
    pub fn place(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let usual = if self.secure { 443 } else { 80 };
        if self.port == usual { host } else { format!("{host}:{}", self.port) }
    }

    /// Whether both are the same server.
    pub fn is_near(&self, other: &Url) -> bool {
        (self.secure, &self.host, self.port) == (other.secure, &other.host, other.port)
    }
}

/// Without the password: this is what gets into messages.
impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}{}", if self.secure { "https" } else { "http" }, self.place(), self.path)
    }
}

fn scheme(text: &str) -> Option<(bool, &str)> {
    let (scheme, rest) = text.trim_start().split_once("://")?;
    match scheme.to_ascii_lowercase().as_str() {
        "http" => Some((false, rest)),
        "https" => Some((true, rest)),
        _ => None,
    }
}

/// A path as it may be sent: without the part after `#`, which is only for
/// the reader, and with everything unusual written in hexadecimal digits.
fn sendable(path: &str) -> String {
    let path = path.split('#').next().unwrap_or_default();
    let mut out = String::with_capacity(path.len() + 1);
    if !path.starts_with('/') {
        out.push('/');
    }
    for b in path.bytes() {
        match b {
            b'!'..=b'~' if !b"\"<>\\^`{|}".contains(&b) => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Text with `%20` and the like as what they stand for.
fn decoded(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let digits = b.get(i + 1..i + 3).and_then(|d| std::str::from_utf8(d).ok());
        match digits.filter(|_| b[i] == b'%').and_then(|d| u8::from_str_radix(d, 16).ok()) {
            Some(value) => {
                out.push(value);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Follows the `.` and `..` in a path.
fn without_dots(path: &str) -> String {
    let (page, query) = path.find('?').map_or((path, ""), |i| path.split_at(i));
    let mut parts: Vec<&str> = Vec::new();
    let mut open = false;
    for part in page.split('/').skip(1) {
        open = matches!(part, "." | "..");
        match part {
            "." => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    // What ends in dots is a folder.
    format!("/{}{}{query}", parts.join("/"), if open && !parts.is_empty() { "/" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(u: &str) -> Option<String> {
        Url::parse(u).map(|u| u.to_string())
    }

    #[test]
    fn addresses() {
        assert_eq!(text("http://a.uz").as_deref(), Some("http://a.uz/"));
        assert_eq!(text(" HTTPS://A.uz:443/B c.mp4?x=1#t=5 ").as_deref(), Some("https://a.uz/B%20c.mp4?x=1"));
        assert_eq!(text("http://a.uz?x").as_deref(), Some("http://a.uz/?x"));
        assert_eq!(text("http://[::1]:8080/a").as_deref(), Some("http://[::1]:8080/a"));
        let u = Url::parse("http://me:p%40ss@nas.local:81/f").unwrap();
        assert_eq!((u.user.as_deref(), u.port, u.to_string().contains("ss")), (Some("me:p@ss"), 81, false));
        for bad in ["", "film.mp4", "/a/b", "ftp://a/b", "http://", "http://a:b:c/", "http://a b/", "http://a:99999/"] {
            assert_eq!(text(bad), None, "{bad}");
        }
    }

    #[test]
    fn links() {
        let u = Url::parse("https://a.uz/x/y/list.m3u8?key=1").unwrap();
        for (link, to) in [
            ("seg.ts", "https://a.uz/x/y/seg.ts"),
            ("../z/seg.ts?a=/../b", "https://a.uz/x/z/seg.ts?a=/../b"),
            ("./a/./b/..", "https://a.uz/x/y/a/"),
            ("/top.ts", "https://a.uz/top.ts"),
            ("//b.uz/c", "https://b.uz/c"),
            ("http://c.uz/d", "http://c.uz/d"),
            ("?key=2", "https://a.uz/x/y/list.m3u8?key=2"),
            ("../../../../e", "https://a.uz/e"),
        ] {
            assert_eq!(u.join(link).unwrap().to_string(), to, "{link}");
        }
    }

    #[test]
    fn names() {
        let name = |u: &str| Url::parse(u).unwrap().name();
        assert_eq!(name("http://a.uz/v/O%CA%BBtkan%20kunlar.mp4?token=1"), "Oʻtkan kunlar.mp4");
        assert_eq!(name("http://a.uz/live/"), "live");
        assert_eq!(name("http://a.uz/"), "a.uz");
        assert_eq!(name("http://a.uz/100%"), "100%");
        assert_eq!(name("http://a.uz/tv/sport/index.m3u8?x=1"), "sport");
        assert_eq!(name("http://a.uz/tv/film.ism/.m3u8"), "film.ism");
        assert_eq!(name("http://a.uz/tv/film.m3u8"), "film.m3u8");
        assert_eq!(name("http://a.uz/master.m3u8"), "a.uz");
    }
}
