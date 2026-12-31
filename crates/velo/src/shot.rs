//! Saves the picture on screen as PNG in `Pictures/Velo` and copies it to the
//! clipboard.

use std::io::BufWriter;
use std::path::{Path, PathBuf};

use velo_core::Micros;
use velo_render::Shot;

use crate::desktop;

pub struct Saved {
    pub path: PathBuf,
    /// It is on the clipboard too.
    pub copied: bool,
}

/// `film_00-12-34.567.png`
fn file_name(video: &Path, at: Micros) -> String {
    let name = crate::library::name(video);
    let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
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
pub fn save(shot: Shot, video: &Path, at: Micros, done: impl FnOnce(Result<Saved, String>) + Send + 'static) {
    let name = file_name(video, at);
    let spawned = std::thread::Builder::new().name("velo-shot".into()).spawn(move || {
        let r = desktop::pictures()
            .ok_or_else(|| crate::lang::t().no_pictures_folder.to_string())
            .and_then(|dir| write(&shot, &dir.join("Velo"), &name).map_err(|e| e.to_string()))
            .map(|path| Saved { copied: desktop::copy_picture(&shot, &path), path });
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
    fn named_after_the_video_and_the_time() {
        assert_eq!(file_name(Path::new("/v/film.uz.mkv"), 754_567_000), "film.uz_00-12-34.567.png");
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
