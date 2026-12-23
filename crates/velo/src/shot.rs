//! Saves screenshots as PNG in `Pictures/Velo`.

use std::io::BufWriter;
use std::path::{Path, PathBuf};

use velo_core::Micros;
use velo_render::Shot;

/// The user's picture folder: `XDG_PICTURES_DIR` from `user-dirs.dirs`, else
/// `~/Pictures`.
fn pictures() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let text = std::fs::read_to_string(config.unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs"));
    Some(text.ok().and_then(|t| parse_user_dirs(&t, &home)).unwrap_or_else(|| home.join("Pictures")))
}

fn parse_user_dirs(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text.lines().find_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR="))?.trim().trim_matches('"');
    match value.strip_prefix("$HOME") {
        Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
        None => Some(PathBuf::from(value)).filter(|p| p.is_absolute()),
    }
}

/// `film_00-12-34.567.png`
fn file_name(video: &Path, at: Micros) -> String {
    let stem = video.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
    let ms = at.max(0) / 1000;
    let (h, m, s, ms) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    format!("{stem}_{h:02}-{m:02}-{s:02}.{ms:03}.png")
}

fn write(shot: &Shot, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(name);
    let mut enc = png::Encoder::new(BufWriter::new(std::fs::File::create(&path)?), shot.width, shot.height);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc.write_header()?;
    w.write_image_data(&shot.rgb)?;
    w.finish()?;
    Ok(path)
}

/// Encodes and writes in the background (a 4K PNG takes a while); `done` gets
/// the file or what went wrong.
pub fn save(shot: Shot, video: &Path, at: Micros, done: impl FnOnce(Result<PathBuf, String>) + Send + 'static) {
    let name = file_name(video, at);
    let spawned = std::thread::Builder::new().name("velo-shot".into()).spawn(move || {
        let r = pictures()
            .ok_or_else(|| "rasmlar papkasi topilmadi".to_string())
            .and_then(|dir| write(&shot, &dir.join("Velo"), &name).map_err(|e| e.to_string()));
        done(r)
    });
    if let Err(e) = spawned {
        log::warn!("screenshot: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_folders() {
        assert_eq!(file_name(Path::new("/v/film.uz.mkv"), 754_567_000), "film.uz_00-12-34.567.png");
        let home = Path::new("/home/a");
        let p = |t: &str| parse_user_dirs(t, home);
        assert_eq!(p("# x\nXDG_PICTURES_DIR=\"$HOME/Rasmlar\"\n"), Some("/home/a/Rasmlar".into()));
        assert_eq!(p("XDG_PICTURES_DIR=\"/data/pics\""), Some("/data/pics".into()));
        assert_eq!(p("XDG_MUSIC_DIR=\"$HOME/M\""), None);
    }

    #[test]
    fn png_reads_back_the_same() {
        let dir = std::env::temp_dir().join(format!("velo-shot-{}", std::process::id()));
        let shot = Shot { width: 2, height: 1, rgb: vec![255, 0, 0, 1, 2, 3] };
        let path = write(&shot, &dir, "a.png").unwrap();
        let mut r = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap())).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        r.next_frame(&mut buf).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(buf, shot.rgb);
    }
}
