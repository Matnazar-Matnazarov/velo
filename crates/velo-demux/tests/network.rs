//! Videos from a server are the same as those on the disk.

use std::path::{Path, PathBuf};

use velo_core::{Demuxer, Packet};
use velo_net::testing::{Server, Way};

const FOLDER: &str = "/var/tmp/velo-fixtures";

fn all(d: &mut dyn Demuxer) -> Vec<Packet> {
    std::iter::from_fn(|| d.read_packet().unwrap()).collect()
}

fn same(name: &str, a: &[Packet], b: &[Packet]) {
    assert_eq!(a.len(), b.len(), "{name}");
    for (a, b) in a.iter().zip(b) {
        assert!((a.stream, a.pts, a.keyframe) == (b.stream, b.pts, b.keyframe) && a.data == b.data, "{name}: {}", a.pts);
    }
}

#[test]
fn every_container_plays_from_a_server() {
    let files = [
        "h264_high.mp4",
        "h264_high.mkv",
        "h264.ts",
        "hevc.m2ts",
        "wrap.ts",
        "vp9.webm",
        "mpeg2.vob",
        "chapters.mp4",
        "inband_fragments.mp4",
        "tracks.mkv",
    ];
    let mut tried = 0;
    for name in files {
        let path = Path::new(FOLDER).join(name);
        let Ok(bytes) = std::fs::read(&path) else { continue };
        tried += 1;
        let mut ours = velo_demux::open(&path).unwrap();
        let (packets, duration) = (all(&mut *ours), ours.duration());
        for way in [Way::default(), Way { cut_after: Some(150_000), ..Way::default() }] {
            let server = Server::of(bytes.clone(), way);
            let mut d = velo_demux::open(&PathBuf::from(server.url("/film.bin").to_string())).unwrap();
            assert_eq!(d.duration(), duration, "{name}");
            same(name, &all(&mut *d), &packets);
            let to = duration.unwrap_or(0) / 2;
            assert_eq!(d.seek(to).unwrap(), ours.seek(to).unwrap(), "{name}");
            same(name, &all(&mut *d), &all(&mut *ours));
        }
        // Without a length, as television is sent.
        let server = Server::of(bytes, Way { parts: false, chunked: true, ..Way::default() });
        match velo_demux::open(&PathBuf::from(server.url("/film.bin").to_string())) {
            Ok(mut d) => same(name, &all(&mut *d), &packets),
            Err(e) => panic!("{name}: {e}"),
        }
    }
    eprintln!("{tried} of {} files tried", files.len());
}

#[test]
fn what_is_no_video_says_so() {
    let server = Server::of(b"<!doctype html><title>Not found</title>".to_vec(), Way::default());
    let open = |path: &str| velo_demux::open(&PathBuf::from(server.url(path).to_string())).err().unwrap().to_string();
    assert!(open("/film.bin").contains("unknown container"));
    assert!(open("/gone").contains("404"));
}
