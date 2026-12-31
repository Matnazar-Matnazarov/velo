//! velo — a pure-Rust video player.

// No console window next to the player on Windows; see `desktop::prepare`.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod clock;
mod desktop;
mod lang;
mod library;
mod pipeline;
mod playlist;
mod scale;
mod settings;
mod shot;
mod store;
mod thumbs;
mod tracks;
mod ui;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use pipeline::{Output, Pipeline};
use winit::event_loop::EventLoop;

fn usage() -> ! {
    eprintln!("usage: velo [--cpu | --gpu] [file...]");
    eprintln!("Without a file Velo shows its start screen; extra files open in their own windows.");
    eprintln!("Press F1 in the player for the list of keys.");
    std::process::exit(2);
}

/// Decodes as fast as possible and reports speed: `velo --bench [--cpu|--gpu] file [seconds]`.
fn bench(path: PathBuf, mode: velo_video::Mode, seconds: f64) {
    // Measures decoding as the player does it: GPU frames stay on the GPU.
    let zero_copy = std::env::var_os("VELO_NO_ZERO_COPY").is_none();
    velo_core::ZERO_COPY.store(zero_copy, std::sync::atomic::Ordering::Relaxed);
    let p = match Pipeline::start(path, mode, 0, |_| None, || {}) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("velo: {e}");
            std::process::exit(1);
        }
    };
    let v = &p.info.video;
    println!("{}x{} {} via {}", v.width, v.height, v.codec, p.info.decoder);
    let start = Instant::now();
    let (mut n, mut first, mut last) = (0u64, None, 0);
    while start.elapsed().as_secs_f64() < seconds {
        match p.frames.recv_timeout(Duration::from_secs(5)) {
            Ok(Output::Frame { frame, .. }) => {
                n += 1;
                first.get_or_insert(frame.pts);
                last = frame.pts;
            }
            Ok(Output::End { .. }) => break,
            Ok(Output::Error(e) | Output::Lost { why: e, .. }) => println!("error: {e}"),
            Ok(Output::Decoder(d)) => println!("switched to {d}"),
            Err(_) => {
                println!("stalled");
                break;
            }
        }
    }
    let t = start.elapsed().as_secs_f64();
    let media = (last - first.unwrap_or(0)) as f64 / 1e6;
    println!("{n} frames in {t:.2} s = {:.1} fps, {:.2}x realtime", n as f64 / t, media / t);
}

fn main() {
    desktop::prepare();
    if let Some((name, value)) = velo_render::loader_setting() {
        // SAFETY: nothing else runs yet that could read the environment.
        unsafe { std::env::set_var(name, value) };
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("velo=info,warn,cros_codecs=off")).init();
    let mut mode = velo_video::Mode::Auto;
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut bench_secs = None;
    for a in std::env::args_os().skip(1) {
        match a.to_str() {
            Some("--bench") => bench_secs = Some(10.0),
            Some(n) if bench_secs.is_some() && !paths.is_empty() && n.parse::<f64>().is_ok() => {
                bench_secs = n.parse().ok()
            }
            Some("--cpu") => mode = velo_video::Mode::Cpu,
            Some("--gpu") => mode = velo_video::Mode::Gpu,
            Some("-h" | "--help") => usage(),
            Some("-V" | "--version") => {
                println!("velo {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            url => paths.push(match url.and_then(desktop::file_path) {
                Some(file) => file,
                None if a.to_str().is_some_and(velo_demux::Url::is_one) => a.into(),
                // A video has to be found again from any folder.
                None => std::path::absolute(&a).unwrap_or(a.into()),
            }),
        }
    }
    if let Some(s) = bench_secs {
        let Some(path) = paths.into_iter().next() else { usage() };
        bench(path, mode, s);
        return;
    }
    let mut paths = paths.into_iter();
    let path = paths.next().unwrap_or_default();
    for extra in paths {
        app::spawn_window(Some(&extra));
    }

    let event_loop = match EventLoop::<app::Wake>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("velo: {e}");
            std::process::exit(1);
        }
    };
    app::run(event_loop, path, mode);
}
