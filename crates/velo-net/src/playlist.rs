//! Playlists of HTTP Live Streaming (`.m3u8`): a film or a broadcast in pieces
//! of a few seconds, often in several qualities.

use crate::Url;

/// More pieces than a day of the shortest ones has.
const MOST: usize = 200_000;

/// What a playlist turns out to be.
pub enum Playlist {
    Master(Master),
    Media(List),
}

/// The qualities something can be had in.
#[derive(Default)]
pub struct Master {
    pub variants: Vec<Variant>,
    pub sounds: Vec<Sound>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub url: Url,
    /// Bits in a second at most.
    pub bandwidth: u64,
    pub height: u32,
    /// As in `avc1.64001f,mp4a.40.2`; empty if not said.
    pub codecs: String,
    /// The group its sound is in, when that comes on its own.
    pub audio: Option<String>,
}

/// Sound that is not in the same pieces as the pictures.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub group: String,
    pub name: String,
    pub language: Option<String>,
    pub default: bool,
    /// Without one it is in the pieces of the variant.
    pub url: Option<Url>,
}

/// The pieces of one quality.
#[derive(Clone, Default)]
pub struct List {
    pub pieces: Vec<Piece>,
    /// Number of the first one: those of a broadcast come and go.
    pub first: u64,
    /// The longest piece, in seconds.
    pub target: f64,
    /// No more will come.
    pub ended: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub url: Url,
    pub part: Option<Part>,
    pub seconds: f64,
    /// Seconds from the start of the list.
    pub start: f64,
    /// Counts the places where the timestamps start anew.
    pub era: u64,
    pub key: Option<Key>,
    /// What has to come before pieces of MP4.
    pub map: Option<Map>,
    /// The server says that it is missing.
    pub gap: bool,
}

/// A file or a part of it.
pub type Map = (Url, Option<Part>);

/// First byte and length.
pub type Part = (u64, u64);

#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub url: Url,
    pub iv: [u8; 16],
}

/// Name and value of what a tag says: `A=1,B="x,y"`.
fn attributes(mut s: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    while let Some((name, rest)) = s.split_once('=') {
        let (value, after) = match rest.strip_prefix('"') {
            Some(r) => match r.split_once('"') {
                Some((v, after)) => (v, after),
                None => (r, ""),
            },
            None => {
                let end = rest.find(',').unwrap_or(rest.len());
                (rest[..end].trim(), &rest[end..])
            }
        };
        found.push((name.trim(), value));
        s = after.trim_start().trim_start_matches(',');
    }
    found
}

fn value<'a>(all: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    all.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| *v)
}

/// `length` or `length@first`; without a first byte it follows `after`.
fn part(s: &str, after: u64) -> Option<Part> {
    let (len, first) = match s.split_once('@') {
        Some((len, first)) => (len, first.trim().parse().ok()?),
        None => (s, after),
    };
    Some((first, len.trim().parse().ok()?))
}

fn number(hex: &str) -> Option<[u8; 16]> {
    let hex = hex.strip_prefix("0x").or(hex.strip_prefix("0X"))?;
    (hex.len() <= 32).then(|| u128::from_str_radix(hex, 16).ok()).flatten().map(u128::to_be_bytes)
}

impl Playlist {
    pub fn is_one(head: &[u8]) -> bool {
        head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head).starts_with(b"#EXTM3U")
    }

    /// Reads one that came from `base`. An error says what cannot be played.
    pub fn parse(text: &str, base: &Url) -> Result<Playlist, String> {
        if text.contains("#EXT-X-STREAM-INF") {
            return master(text, base).map(Playlist::Master);
        }
        List::parse(text, base).map(Playlist::Media)
    }
}

fn master(text: &str, base: &Url) -> Result<Master, String> {
    let mut m = Master::default();
    let mut about: Option<Vec<(&str, &str)>> = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(a) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            about = Some(attributes(a));
        } else if let Some(a) = line.strip_prefix("#EXT-X-MEDIA:").map(attributes) {
            if value(&a, "TYPE") == Some("AUDIO") {
                m.sounds.push(Sound {
                    group: value(&a, "GROUP-ID").unwrap_or_default().into(),
                    name: value(&a, "NAME").unwrap_or_default().into(),
                    language: value(&a, "LANGUAGE").map(str::to_lowercase),
                    default: value(&a, "DEFAULT") == Some("YES"),
                    url: value(&a, "URI").and_then(|u| base.join(u)),
                });
            }
        } else if !line.starts_with('#')
            && let Some(a) = about.take()
            && let Some(url) = base.join(line)
        {
            let height = value(&a, "RESOLUTION").and_then(|r| r.split_once(['x', 'X'])?.1.parse().ok());
            m.variants.push(Variant {
                url,
                bandwidth: value(&a, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0),
                height: height.unwrap_or(0),
                codecs: value(&a, "CODECS").unwrap_or_default().to_lowercase(),
                audio: value(&a, "AUDIO").map(str::to_string),
            });
        }
    }
    if m.variants.is_empty() { Err("an empty playlist".into()) } else { Ok(m) }
}

impl List {
    pub fn parse(text: &str, base: &Url) -> Result<List, String> {
        let mut l = List::default();
        let (mut seconds, mut start, mut era, mut gap) = (None, 0.0, 0, false);
        let mut wanted: Option<&str> = None;
        let mut end = 0;
        let mut map = None;
        // The key, and the number it starts with if that is not said anew.
        let mut key: Option<(Url, Option<[u8; 16]>)> = None;
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let Some(tag) = line.strip_prefix('#') else {
                let Some(url) = base.join(line) else { continue };
                if l.pieces.len() >= MOST {
                    return Err("an endless playlist".into());
                }
                let part = wanted.take().and_then(|p| part(p, end));
                end = part.map_or(0, |(first, len)| first.saturating_add(len));
                let number = l.first + l.pieces.len() as u64;
                let key = key
                    .as_ref()
                    .map(|(url, iv)| Key { url: url.clone(), iv: iv.unwrap_or((number as u128).to_be_bytes()) });
                let seconds = seconds.take().unwrap_or(l.target);
                let gap = std::mem::take(&mut gap);
                l.pieces.push(Piece { url, part, seconds, start, era, key, map: map.clone(), gap });
                start += seconds;
                continue;
            };
            let (name, rest) = tag.split_once(':').unwrap_or((tag, ""));
            match name {
                "EXTINF" => {
                    let s = rest.split(',').next().unwrap_or_default().trim().parse::<f64>().ok();
                    seconds = s.filter(|s| (0.0..86_400.0).contains(s));
                }
                "EXT-X-TARGETDURATION" => l.target = rest.trim().parse().unwrap_or(0.0),
                "EXT-X-MEDIA-SEQUENCE" => l.first = rest.trim().parse().unwrap_or(0),
                "EXT-X-DISCONTINUITY-SEQUENCE" => era = rest.trim().parse().unwrap_or(0),
                "EXT-X-DISCONTINUITY" => era += 1,
                "EXT-X-ENDLIST" => l.ended = true,
                "EXT-X-GAP" => gap = true,
                "EXT-X-BYTERANGE" => wanted = Some(rest),
                "EXT-X-MAP" => {
                    let a = attributes(rest);
                    let url = value(&a, "URI").and_then(|u| base.join(u));
                    map = url.map(|u| (u, value(&a, "BYTERANGE").and_then(|p| part(p, 0))));
                }
                "EXT-X-KEY" => {
                    let a = attributes(rest);
                    let url = value(&a, "URI").and_then(|u| base.join(u));
                    key = match value(&a, "METHOD") {
                        None | Some("NONE") => None,
                        Some("AES-128") if value(&a, "KEYFORMAT").is_none_or(|f| f == "identity") => {
                            let url = url.ok_or("a key without an address")?;
                            Some((url, value(&a, "IV").and_then(number)))
                        }
                        // What shops protect their films with.
                        Some(other) => return Err(format!("protected with {other}")),
                    };
                }
                _ => {}
            }
        }
        if l.target <= 0.0 {
            l.target = l.pieces.iter().map(|p| p.seconds).fold(1.0, f64::max);
        }
        Ok(l)
    }

    pub fn seconds(&self) -> f64 {
        self.pieces.last().map_or(0.0, |p| p.start + p.seconds)
    }

    /// The piece that is on at `t` seconds, or the last one before.
    pub fn at(&self, t: f64) -> usize {
        self.pieces.partition_point(|p| p.start <= t).saturating_sub(1)
    }

    /// Where to begin with a broadcast: close to now, but with a little in hand.
    pub fn now(&self) -> usize {
        let from = self.seconds() - 3.0 * self.target;
        self.pieces.iter().position(|p| p.start >= from - 0.1 * self.target).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://tv.example/live/a/list.m3u8?x=1").unwrap()
    }

    fn list(text: &str) -> List {
        List::parse(text, &base()).unwrap()
    }

    #[test]
    fn qualities() {
        let text = "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"O‘zbek, asosiy\",LANGUAGE=\"UZ\",DEFAULT=YES,URI=\"s/a.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2500000,CODECS=\"avc1.64001f,mp4a.40.2\",RESOLUTION=1280x720,AUDIO=\"a\"\n720/i.m3u8\n\
            #EXT-X-STREAM-INF: BANDWIDTH=800000 , RESOLUTION=640x360\r\n/low.m3u8\r\n";
        let Ok(Playlist::Master(m)) = Playlist::parse(text, &base()) else { panic!() };
        assert_eq!(m.variants.len(), 2);
        assert_eq!(m.variants[0].url.to_string(), "https://tv.example/live/a/720/i.m3u8");
        assert_eq!((m.variants[0].bandwidth, m.variants[0].height), (2_500_000, 720));
        assert_eq!(
            (m.variants[0].codecs.as_str(), m.variants[0].audio.as_deref()),
            ("avc1.64001f,mp4a.40.2", Some("a"))
        );
        assert_eq!(
            (m.variants[1].url.to_string().as_str(), m.variants[1].height),
            ("https://tv.example/low.m3u8", 360)
        );
        assert_eq!((m.sounds[0].name.as_str(), m.sounds[0].language.as_deref()), ("O‘zbek, asosiy", Some("uz")));
    }

    #[test]
    fn a_film() {
        let l = list(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\na.ts\n#EXTINF:4.5,x\nb.ts\n#EXT-X-DISCONTINUITY\n\
             #EXTINF:3\nhttp://other/c.ts\n#EXT-X-ENDLIST\n",
        );
        assert!(l.ended && l.first == 0);
        assert_eq!(l.pieces.iter().map(|p| (p.start, p.era)).collect::<Vec<_>>(), [(0.0, 0), (6.0, 0), (10.5, 1)]);
        assert_eq!(l.pieces[2].url.to_string(), "http://other/c.ts");
        assert_eq!((l.seconds(), l.at(-1.0), l.at(5.9), l.at(6.0), l.at(99.0)), (13.5, 0, 0, 1, 2));
    }

    #[test]
    fn parts_maps_and_keys() {
        let l = list(
            "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-MAP:URI=\"f.mp4\",BYTERANGE=\"700@0\"\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXT-X-BYTERANGE:100@700\n#EXTINF:2,\nf.mp4\n\
             #EXT-X-BYTERANGE:50\n#EXTINF:2,\nf.mp4\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x0A\n#EXTINF:2,\ng.mp4\n\
             #EXT-X-KEY:METHOD=NONE\n#EXTINF:2,\nh.mp4\n",
        );
        let parts: Vec<_> = l.pieces.iter().map(|p| p.part).collect();
        assert_eq!(parts, [Some((700, 100)), Some((800, 50)), None, None]);
        assert_eq!(l.pieces[0].map.as_ref().unwrap().1, Some((0, 700)));
        let last = |i: usize| l.pieces[i].key.as_ref().map(|k| k.iv[15]);
        assert_eq!([last(0), last(1), last(2), last(3)], [Some(7), Some(8), Some(10), None]);
        // The target was not said.
        assert_eq!((l.target, l.ended), (2.0, false));
    }

    #[test]
    fn a_broadcast_starts_near_its_end() {
        let pieces: String = (0..10).map(|i| format!("#EXTINF:4,\n{i}.ts\n")).collect();
        let l = list(&format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n{pieces}"));
        assert_eq!((l.now(), l.first), (7, 100));
        assert_eq!(list("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\na.ts\n").now(), 0);
    }

    #[test]
    fn what_shops_protect_is_told() {
        let text = "#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\"\n#EXTINF:4,\na.ts\n";
        assert_eq!(List::parse(text, &base()).err().unwrap(), "protected with SAMPLE-AES");
    }

    #[test]
    fn nonsense_does_no_harm() {
        for text in
            ["#EXTM3U", "#EXTM3U\n#EXTINF:-1,x\na\n#EXTINF:nan\nb", "#EXTM3U\n#EXT-X-MAP:\n#EXT-X-KEY:\n=,=\n\"\n"]
        {
            let l = list(text);
            assert!(l.seconds().is_finite() && l.at(5.0) <= l.pieces.len());
        }
        assert!(attributes("A=\"x,B=2").len() == 1 && attributes("=").len() == 1 && attributes(",,").is_empty());
    }
}
