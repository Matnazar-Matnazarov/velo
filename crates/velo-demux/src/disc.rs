//! What a DVD says about the films on it. That is in a file of its own
//! (`VTS_01_0.IFO` for `VTS_01_1.VOB`): the pictures and the sound do not know
//! which language they are in, nor the subtitles which colours they have.

use std::path::Path;

use velo_core::ColorSpace;

/// Larger than any such file.
const LARGEST: u64 = 4 << 20;
const SECTOR: usize = 2048;

/// What there is to know about the streams of a film.
#[derive(Debug, Default, PartialEq)]
pub struct Disc {
    /// Streams of sound as they are numbered in the file, and their languages.
    pub sound: Vec<(u16, Option<String>)>,
    pub subtitles: Vec<(u16, Option<String>)>,
    /// The size of the pictures and the colours, as readers of subtitles want
    /// to be told.
    pub about: String,
}

impl Disc {
    /// For a film with a name as on a disc.
    pub fn next_to(film: &Path) -> Option<Self> {
        let name = film.file_name()?.to_str()?;
        let [b'V' | b'v', b'T' | b't', b'S' | b's', b'_', a, b, b'_', b'1'..=b'9', b'.', ..] = *name.as_bytes() else {
            return None;
        };
        let number = [a, b].map(char::from);
        let kinds = [["VTS", "IFO"], ["vts", "ifo"], ["VTS", "BUP"], ["vts", "bup"]];
        kinds.iter().find_map(|[start, end]| {
            let path = film.with_file_name(format!("{start}_{}{}_0.{end}", number[0], number[1]));
            let fits = std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= LARGEST);
            Self::parse(&std::fs::read(path).ok().filter(|_| fits)?)
        })
    }

    fn parse(b: &[u8]) -> Option<Self> {
        if !b.starts_with(b"DVDVIDEO-VTS") {
            return None;
        }
        let byte = |at: usize| b.get(at).copied();
        let word = |at: usize| Some(u16::from_be_bytes(*b.get(at..)?.first_chunk()?));
        let long = |at: usize| Some(u32::from_be_bytes(*b.get(at..)?.first_chunk()?));
        let language = |at: usize| {
            let l = b.get(at..at + 2).filter(|l| l.iter().all(u8::is_ascii_alphabetic))?;
            Some(String::from_utf8_lossy(l).to_lowercase())
        };
        // The longest of the ways through the film; the others are parts of it.
        let ways = long(0xcc)? as usize * SECTOR;
        let way = (0..word(ways)?.min(99) as usize)
            .filter_map(|i| Some(ways + long(ways + 8 + i * 8 + 4)? as usize))
            .max_by_key(|&w| long(w + 4).map(|time| time >> 8))?;

        let is_wide = byte(0x200)? >> 2 & 3 == 3;
        let lines = if byte(0x200)? >> 4 & 3 == 1 { 576 } else { 480 };
        let mut about = format!("size: 720x{lines}\npalette: ");
        for i in 0..16 {
            let [_, y, cr, cb] = long(way + 0xa4 + i * 4)?.to_be_bytes();
            let [r, g, b] = ColorSpace::Bt601.rgb(y, cb, cr);
            about.push_str(&format!("{}{r:02x}{g:02x}{b:02x}", if i > 0 { ", " } else { "" }));
        }
        let sound = (0..byte(0x203)?.min(8) as usize).filter_map(|i| {
            let number = word(way + 0x0c + i * 2).filter(|v| v >> 15 != 0)? >> 8 & 7;
            let kind = 0x204 + i * 8;
            let id = match byte(kind)? >> 5 {
                0 => 0xbd80,
                2 | 3 => 0xc000,
                4 => 0xbda0,
                6 => 0xbd88,
                _ => return None,
            };
            Some((id + number, language(kind + 2)))
        });
        let subtitles = (0..byte(0x255)?.min(32) as usize).filter_map(|i| {
            let v = long(way + 0x1c + i * 4).filter(|v| v >> 31 != 0)?;
            // There may be others for screens of another shape.
            let number = if is_wide { v >> 16 } else { v >> 24 } as u16 & 31;
            Some((0xbd20 + number, language(0x256 + i * 6 + 2)))
        });
        Some(Self { sound: sound.collect(), subtitles: subtitles.collect(), about })
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A wide film with two languages: sound in AC-3 and DTS, and subtitles.
    pub fn file() -> Vec<u8> {
        let mut b = vec![0; 2 * SECTOR];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, b"DVDVIDEO-VTS");
        put(0xcc, &[0, 0, 0, 1]);
        put(0x200, &[0b0101_1100]);
        put(0x203, &[2, 0, 0, b'e', b'n']);
        put(0x20c, &[6 << 5, 0, b'u', b'z']);
        put(0x255, &[2, 1, 0, b'E', b'N', 0, 0, 1, 0, 0, 0]);
        // Two ways: one of a minute, and the film.
        put(SECTOR, &[0, 2]);
        put(SECTOR + 8 + 4, &[0, 0, 0, 100]);
        put(SECTOR + 16 + 4, &[0, 0, 1, 0]);
        put(SECTOR + 100 + 4, &[0, 1, 0, 0x40]);
        let way = SECTOR + 256;
        put(way + 4, &[1, 0x30, 0, 0x40]);
        put(way + 0x0c, &[0x80, 0, 0x81, 0]);
        put(way + 0x1c, &[0x80, 0, 1, 0, 0x81, 2, 3, 0]);
        put(way + 0xa4, &[0, 16, 128, 128, 0, 235, 128, 128, 0, 81, 240, 90]);
        b
    }

    #[test]
    fn a_wide_film_in_two_languages() {
        let d = Disc::parse(&file()).unwrap();
        assert_eq!(d.sound, [(0xbd80, Some("en".into())), (0xbd89, Some("uz".into()))]);
        assert_eq!(d.subtitles, [(0xbd20, Some("en".into())), (0xbd22, None)]);
        let red = d.about.strip_prefix("size: 720x576\npalette: 000000, ffffff, ").unwrap();
        assert!(red.starts_with("fe0000") || red.starts_with("ff0000"), "{red}");
        assert_eq!(red.matches(", ").count(), 13);
    }

    #[test]
    fn damage_is_survived() {
        let good = file();
        for n in 0..good.len() {
            Disc::parse(&good[..n]);
        }
        for n in (0..0x300).chain(SECTOR..SECTOR + 600) {
            let mut bad = good.clone();
            bad[n] = 0xff;
            Disc::parse(&bad);
        }
    }

    #[test]
    fn only_names_as_on_a_disc() {
        let dir = std::env::temp_dir().join(format!("velo-disc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("VTS_02_0.IFO"), file()).unwrap();
        assert!(Disc::next_to(&dir.join("VTS_02_1.VOB")).is_some());
        assert!(Disc::next_to(&dir.join("VTS_03_1.VOB")).is_none());
        assert!(Disc::next_to(&dir.join("film.vob")).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
