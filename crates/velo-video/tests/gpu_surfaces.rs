//! Zero-copy pictures: decoder surfaces are reused, but never while a frame
//! that points at one is still alive. Separate from `gpu.rs` because
//! `ZERO_COPY` is process-wide.

#![cfg(target_os = "linux")]

use std::collections::{HashSet, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::Ordering;

use velo_core::{StreamKind, VideoFrame};
use velo_video::Mode;

/// Identifies the GPU memory behind a frame (each DMA-BUF has its own inode).
fn memory(f: &VideoFrame) -> u64 {
    let fd = f.gpu.as_ref().expect("zero-copy frame").planes[0].fd.try_clone().unwrap();
    std::fs::File::from(fd).metadata().unwrap().ino()
}

#[test]
fn held_frames_keep_their_surface_and_free_ones_are_reused() {
    for name in ["h264_high.mp4", "hevc.mp4", "vp9.webm"] {
        let path = Path::new("/var/tmp/velo-fixtures").join(name);
        if !path.exists() {
            eprintln!("skip {name}: fixture missing");
            continue;
        }
        velo_core::ZERO_COPY.store(true, Ordering::Relaxed);
        let mut d = velo_demux::open(&path).unwrap();
        let s = d.streams().iter().find(|s| s.kind == StreamKind::Video).unwrap().clone();
        let mut dec = match velo_video::open(&s, Mode::Gpu) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("skip {name}: {e}");
                continue;
            }
        };
        // As a player does: a few frames queued or on screen at a time.
        let mut held: VecDeque<VideoFrame> = VecDeque::new();
        let mut seen = HashSet::new();
        let mut frames = 0;
        while let Some(p) = d.read_packet().unwrap() {
            if p.stream != s.index {
                continue;
            }
            dec.send(&p).unwrap();
            while let Some(f) = dec.receive() {
                frames += 1;
                seen.insert(memory(&f));
                held.push_back(f);
                if held.len() > 8 {
                    held.pop_front();
                }
                let distinct: HashSet<u64> = held.iter().map(memory).collect();
                assert_eq!(distinct.len(), held.len(), "{name}: a held surface was reused at frame {frames}");
            }
        }
        assert!(seen.len() < 40, "{name}: {} surfaces for {frames} frames, not reused", seen.len());
    }
}
