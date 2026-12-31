//! Finds fonts: those of the system, those that come inside a video, and the
//! one of the interface for all that has no better one.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use ttf_parser::{Face, Tag, name, name_id, os2};

use crate::draw::is_nothing;

/// No table that is looked at is larger, and no font file is.
const TABLE: u32 = 1 << 20;
const LARGEST: u64 = 200 << 20;
/// Letters this much bolder than the font are made thick, as Windows does.
const THICKER: u16 = 150;

/// Where the bytes of a font are: a file of its own, or a part of a video.
#[derive(Clone, PartialEq)]
pub struct Bytes {
    place: Place,
    at: u64,
    len: u64,
}

#[derive(Clone)]
enum Place {
    File(PathBuf),
    Held(Arc<[u8]>),
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Place::File(a), Place::File(b)) => a == b,
            (Place::Held(a), Place::Held(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

impl Bytes {
    /// The `len` bytes at `at` in a file.
    pub fn of(path: &Path, at: u64, len: u64) -> Self {
        Self { place: Place::File(path.into()), at, len }
    }

    /// Those of a video that is not on this computer.
    pub fn held(bytes: Arc<[u8]>) -> Self {
        Self { at: 0, len: bytes.len() as u64, place: Place::Held(bytes) }
    }

    fn open(&self) -> Option<Box<dyn ReadSeek>> {
        Some(match &self.place {
            Place::File(path) => Box::new(File::open(path).ok()?),
            Place::Held(b) => Box::new(Cursor::new(b.clone())),
        })
    }

    fn name(&self) -> String {
        match &self.place {
            Place::File(path) => path.display().to_string(),
            Place::Held(_) => "loaded".into(),
        }
    }
}

/// What is known about a font without having read it all.
struct Known {
    bytes: Bytes,
    /// Which one it is in a file with several.
    face: u32,
    /// All in small letters: its families, and its own full names.
    families: Vec<String>,
    names: Vec<String>,
    weight: u16,
    /// How far it is from being neither narrow nor wide.
    odd_width: u16,
    italic: bool,
    letters: os2::UnicodeRanges,
}

/// The bytes of a font, which can be many megabytes. Several looks of a font
/// share them.
#[derive(Clone)]
enum Data {
    Own(&'static [u8]),
    Read(Arc<[u8]>),
}

/// A font that is in use.
pub struct Font {
    data: Data,
    /// Where `data` comes from.
    from: Option<Bytes>,
    face: u32,
    /// The weight that is asked of a font with many.
    weight: f32,
    pub thicken: bool,
    pub slant: bool,
}

impl Font {
    /// Reading the tables of a font takes no longer than keeping them would.
    pub fn face(&self) -> Option<Face<'_>> {
        let data = match &self.data {
            Data::Own(d) => d,
            Data::Read(d) => &d[..],
        };
        let mut face = Face::parse(data, self.face).ok()?;
        if face.is_variable() {
            let _ = face.set_variation(Tag::from_bytes(b"wght"), self.weight);
        }
        Some(face)
    }
}

/// The looks of a font that a style asks for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Wanted {
    pub family: Arc<str>,
    pub weight: u16,
    pub italic: bool,
}

pub struct Fonts {
    folders: Vec<PathBuf>,
    /// The fonts of the system. Looked for in the background, as there can be
    /// thousands.
    system: Arc<OnceLock<Vec<Known>>>,
    /// Those inside the video that is open.
    attached: Vec<Known>,
    used: Vec<Font>,
    chosen: HashMap<Wanted, usize>,
    /// Fonts for letters that others lack.
    others: HashMap<(char, bool, bool), Option<usize>>,
}

/// The font of the interface comes first in [`Fonts::used`].
pub const OWN: usize = 0;

impl Fonts {
    /// `own` is used where nothing else fits.
    pub fn new(own: &'static [u8], folders: Vec<PathBuf>) -> Self {
        let mut fonts = Self {
            folders,
            system: Arc::default(),
            attached: Vec::new(),
            used: Vec::new(),
            chosen: HashMap::new(),
            others: HashMap::new(),
        };
        for (thicken, slant) in [(false, false), (true, false), (false, true), (true, true)] {
            fonts.used.push(Font {
                data: Data::Own(own),
                from: None,
                face: 0,
                weight: 400.0,
                thicken,
                slant,
            });
        }
        fonts
    }

    /// Starts to look for the fonts of the system, so that they are known when
    /// they are needed.
    pub fn prepare(&self) {
        if self.system.get().is_none() {
            let (system, folders) = (self.system.clone(), self.folders.clone());
            let look = move || {
                system.get_or_init(|| look_in(&folders));
            };
            if let Err(e) = std::thread::Builder::new().name("velo-fonts".into()).spawn(look) {
                log::warn!("fonts: {e}");
            }
        }
    }

    /// The same, if `text` has letters that the font of the interface lacks.
    pub fn prepare_for(&self, text: &str) {
        let lacks = |f: &Face| {
            text.chars()
                .any(|c| !c.is_ascii() && !is_nothing(c) && f.glyph_index(c).is_none())
        };
        if self.system.get().is_none() && !text.is_ascii() && self.used[OWN].face().is_some_and(|f| lacks(&f)) {
            self.prepare();
        }
    }

    /// Forgets the fonts of the last video and takes those of the next.
    pub fn attach(&mut self, inside: &[Bytes]) {
        // What has been found so far may be there in a better one now.
        if self.used.len() > 4 || !self.attached.is_empty() || !inside.is_empty() {
            self.used.truncate(4);
            self.chosen.clear();
            self.others.clear();
        }
        self.attached = inside.iter().flat_map(|b| know(b).unwrap_or_default()).collect();
    }

    fn system(&self) -> &[Known] {
        self.system.get_or_init(|| look_in(&self.folders))
    }

    pub fn get(&self, i: usize) -> &Font {
        &self.used[i]
    }

    /// The font of the interface, in the looks nearest to those wanted.
    fn own(weight: u16, italic: bool) -> usize {
        OWN + (weight > 400 + THICKER) as usize + 2 * italic as usize
    }

    /// The font that is nearest to what is wanted.
    pub fn find(&mut self, wanted: &Wanted) -> usize {
        if wanted.family.is_empty() {
            return Self::own(wanted.weight, wanted.italic);
        }
        if let Some(&i) = self.chosen.get(wanted) {
            return i;
        }
        // Fonts for vertical writing are marked with an @.
        let name = wanted.family.trim().trim_start_matches('@').to_lowercase();
        let found = std::iter::once(name.as_str())
            .chain(stand_ins(&name).iter().copied())
            .find_map(|name| {
                let named = |k: &&Known| k.families.iter().chain(&k.names).any(|n| n == name);
                let far = |k: &&Known| {
                    // A full name says it all: "Arial Black" is not a bold Arial.
                    let other = !k.names.iter().any(|n| n == name) as u32;
                    other
                        + k.weight.abs_diff(wanted.weight) as u32 * 2
                        + (k.italic != wanted.italic) as u32 * 100
                        + k.odd_width as u32 * 1000
                };
                let best = self.attached.iter().filter(named).min_by_key(far);
                best.or_else(|| self.system().iter().filter(named).min_by_key(far))
                    .map(|k| (k.bytes.clone(), k.face, k.weight, k.italic))
            });
        let i = found
            .and_then(|f| self.load(f, wanted.weight, wanted.italic))
            .unwrap_or_else(|| {
                log::info!("font {:?} is not there", wanted.family);
                Self::own(wanted.weight, wanted.italic)
            });
        self.chosen.insert(wanted.clone(), i);
        i
    }

    /// A font that has the letter `c`, which the one numbered `first` may
    /// lack; `None` if there is none.
    pub fn with(&mut self, c: char, first: usize, wanted: &Wanted) -> Option<usize> {
        let has = |font: &Font| font.face().is_some_and(|f| f.glyph_index(c).is_some());
        if has(&self.used[first]) {
            return Some(first);
        }
        let own = Self::own(wanted.weight, wanted.italic);
        if has(&self.used[own]) {
            return Some(own);
        }
        let key = (c, wanted.weight > 400 + THICKER, wanted.italic);
        if let Some(&i) = self.others.get(&key) {
            return i;
        }
        // Most likely it is where the letter before it was.
        let known = self
            .others
            .iter()
            .filter(|(k, _)| (k.1, k.2) == (key.1, key.2))
            .find_map(|(_, i)| i.filter(|&i| has(&self.used[i])));
        let i = known.or_else(|| {
            let mut may: Vec<&Known> = self
                .attached
                .iter()
                .chain(self.system())
                .filter(|k| k.letters.contains_char(c))
                .collect();
            may.sort_by_key(|k| {
                let name = k.families.first().map_or("", |f| f.as_str());
                let plain =
                    name.starts_with("noto sans") || name.starts_with("dejavu sans") || name.starts_with("segoe ui");
                let odd = ["mono", "serif", "math", "symbol", "emoji"]
                    .iter()
                    .any(|w| name.contains(w));
                (
                    odd,
                    k.odd_width,
                    !plain,
                    k.italic,
                    k.weight.abs_diff(wanted.weight.min(700)),
                    name.len(),
                )
            });
            // What a font says about itself is not always so.
            may.truncate(12);
            let may: Vec<_> = may
                .into_iter()
                .map(|k| (k.bytes.clone(), k.face, k.weight, k.italic))
                .collect();
            may.into_iter().find_map(|k| {
                let i = self.load(k, wanted.weight, wanted.italic)?;
                if has(&self.used[i]) {
                    return Some(i);
                }
                self.used.truncate(i);
                None
            })
        });
        self.others.insert(key, i);
        i
    }

    fn load(
        &mut self,
        (bytes, face, weight, italic): (Bytes, u32, u16, bool),
        wanted: u16,
        slanted: bool,
    ) -> Option<usize> {
        let same = self
            .used
            .iter()
            .find(|f| f.from.as_ref() == Some(&bytes))
            .map(|f| f.data.clone());
        let Data::Read(data) = same.or_else(|| read(&bytes).map(Data::Read))? else {
            return None;
        };
        let parsed = Face::parse(&data, face).ok()?;
        let many = parsed
            .variation_axes()
            .into_iter()
            .find(|a| a.tag == Tag::from_bytes(b"wght"));
        let weight = many.map_or(weight, |a| (wanted as f32).clamp(a.min_value, a.max_value) as u16);
        self.used.push(Font {
            data: Data::Read(data.clone()),
            from: Some(bytes),
            face,
            weight: weight as f32,
            thicken: wanted > weight.saturating_add(THICKER),
            slant: slanted && !italic,
        });
        Some(self.used.len() - 1)
    }
}

fn read(bytes: &Bytes) -> Option<Arc<[u8]>> {
    log::debug!("font: {}", bytes.name());
    if let Place::Held(b) = &bytes.place {
        return Some(b.clone());
    }
    let mut file = bytes.open()?;
    file.seek(SeekFrom::Start(bytes.at)).ok()?;
    let mut data = Vec::new();
    file.take(bytes.len.min(LARGEST)).read_to_end(&mut data).ok()?;
    Some(data.into())
}

/// Fonts made to take the place of those that come with Windows.
fn stand_ins(name: &str) -> &'static [&'static str] {
    match name {
        "arial" | "helvetica" | "arial unicode ms" => &["liberation sans", "arimo", "nimbus sans"],
        "times new roman" | "times" => &["liberation serif", "tinos", "nimbus roman"],
        "courier new" | "courier" => &["liberation mono", "cousine", "nimbus mono ps"],
        "calibri" => &["carlito"],
        "cambria" => &["caladea"],
        "georgia" => &["gelasio"],
        "arial narrow" => &["liberation sans narrow"],
        "verdana" | "tahoma" | "bitstream vera sans" => &["dejavu sans"],
        "comic sans ms" => &["comic neue", "comic relief"],
        _ => &[],
    }
}

/// All fonts in the folders and those within them.
fn look_in(folders: &[PathBuf]) -> Vec<Known> {
    let began = std::time::Instant::now();
    let mut found = Vec::new();
    let mut open: Vec<(PathBuf, u32)> = folders.iter().map(|f| (f.clone(), 0)).collect();
    while let Some((folder, deep)) = open.pop() {
        for e in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = e.path();
            // Links are followed, but not in circles.
            let Ok(about) = std::fs::metadata(&path) else { continue };
            if about.is_dir() {
                if deep < 6 {
                    open.push((path, deep + 1));
                }
            } else if is_font(&path) {
                found.extend(know(&Bytes::of(&path, 0, about.len())).unwrap_or_default());
            }
        }
    }
    log::info!("{} fonts found in {:.0?}", found.len(), began.elapsed());
    found
}

fn is_font(path: &Path) -> bool {
    let kinds = ["ttf", "otf", "ttc", "otc"];
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| kinds.contains(&e.to_ascii_lowercase().as_str()))
}

/// Reads only the names and the weight of the fonts in a file.
fn know(bytes: &Bytes) -> Option<Vec<Known>> {
    let mut file = bytes.open()?;
    let mut read = |at: u64, len: u32| -> Option<Vec<u8>> {
        // Fonts are small next to these; damaged files say anything.
        if len > TABLE || at.checked_add(len as u64)? > bytes.len {
            return None;
        }
        let mut b = vec![0; len as usize];
        file.seek(SeekFrom::Start(bytes.at + at)).ok()?;
        file.read_exact(&mut b).ok()?;
        Some(b)
    };
    let long = |b: &[u8], at: usize| b.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let head = read(0, 12)?;
    let starts = if head.starts_with(b"ttcf") {
        let n = long(&head, 8)?.min(64);
        let list = read(12, n * 4)?;
        (0..n as usize).filter_map(|i| long(&list, i * 4)).collect()
    } else {
        vec![0]
    };
    let mut found = Vec::new();
    for (face, start) in starts.into_iter().enumerate() {
        let Some(head) = read(start as u64, 12) else { continue };
        let tables = u16::from_be_bytes([head[4], head[5]]) as u32;
        let Some(list) = read(start as u64 + 12, tables * 16) else {
            continue;
        };
        let mut table = |tag: &[u8; 4]| {
            let t = list.as_chunks::<16>().0.iter().find(|t| t.starts_with(tag))?;
            read(long(t, 8)? as u64, long(t, 12)?)
        };
        let Some(names) = table(b"name") else { continue };
        let about = table(b"OS/2");
        let about = about.as_deref().and_then(os2::Table::parse);
        let of = |ids: &[u16]| {
            let all = name::Table::parse(&names).into_iter().flat_map(|t| t.names);
            let mut all: Vec<String> = all
                .filter(|n| ids.contains(&n.name_id))
                .filter_map(|n| Some(n.to_string()?.to_lowercase()))
                .collect();
            all.sort();
            all.dedup();
            all
        };
        found.push(Known {
            bytes: bytes.clone(),
            face: face as u32,
            families: of(&[name_id::FAMILY, name_id::TYPOGRAPHIC_FAMILY]),
            names: of(&[name_id::FULL_NAME, name_id::POST_SCRIPT_NAME]),
            weight: about.map_or(400, |a| a.weight().to_number()),
            odd_width: about.map_or(0, |a| a.width().to_number().abs_diff(5)),
            italic: about.is_some_and(|a| a.style() != ttf_parser::Style::Normal),
            letters: about.map_or(os2::UnicodeRanges(0), |a| a.unicode_ranges()),
        });
    }
    Some(found)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const OWN_FONT: &[u8] = include_bytes!("../../velo-render/assets/ui.ttf");

    fn wanted(family: &str, weight: u16, italic: bool) -> Wanted {
        Wanted {
            family: family.into(),
            weight,
            italic,
        }
    }

    #[test]
    fn a_font_inside_another_file_is_found() {
        // As in a video: with something before and behind it.
        let path = std::env::temp_dir().join(format!("velo-font-{}", std::process::id()));
        std::fs::write(&path, [&[7; 100], OWN_FONT, &[9; 50]].concat()).unwrap();
        let inside = Bytes::of(&path, 100, OWN_FONT.len() as u64);
        let known = know(&inside).unwrap();
        assert_eq!(known.len(), 1);
        let family = known[0].families[0].clone();
        assert!(!known[0].italic && known[0].weight == 500, "{family}");
        let mut fonts = Fonts::new(OWN_FONT, Vec::new());
        fonts.attach(std::slice::from_ref(&inside));
        let i = fonts.find(&wanted(&family.to_uppercase(), 400, false));
        assert!(i >= 4 && !fonts.get(i).thicken);
        let bold = fonts.find(&wanted(&family, 700, true));
        assert!(fonts.get(bold).thicken && fonts.get(bold).slant);
        // They are gone with the video, also from the disk.
        fonts.attach(&[]);
        assert_eq!(fonts.find(&wanted(&family, 400, false)), OWN);
        std::fs::remove_file(&path).unwrap();
        assert!(know(&inside).is_none());
        fonts.attach(&[Bytes::held(OWN_FONT.into())]);
        assert!(fonts.find(&wanted(&family, 400, false)) >= 4);
    }

    #[test]
    fn damaged_fonts_do_no_harm() {
        let path = std::env::temp_dir().join(format!("velo-bad-font-{}", std::process::id()));
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed as usize % n
        };
        for _ in 0..200 {
            let mut bad = OWN_FONT.to_vec();
            for _ in 0..20 {
                // Mostly where the tables are listed and described.
                let at = if next(2) == 0 { next(400) } else { next(bad.len()) };
                bad[at] = next(256) as u8;
            }
            std::fs::write(&path, &bad).unwrap();
            let mut fonts = Fonts::new(OWN_FONT, Vec::new());
            fonts.attach(&[Bytes::of(&path, 0, bad.len() as u64)]);
            let names: Vec<String> = fonts.attached.iter().flat_map(|k| k.families.clone()).collect();
            for n in names {
                let i = fonts.find(&wanted(&n, 400, false));
                fonts.with('ж', i, &wanted(&n, 400, false));
            }
        }
        std::fs::remove_file(&path).unwrap();
    }
}
