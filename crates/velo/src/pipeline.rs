//! Decode thread: reads packets, turns video packets into frames and audio
//! packets into samples for the sound device.
//!
//! The thread blocks when it is far enough ahead (a bounded frame channel,
//! a bounded audio buffer), so it uses no CPU while paused. Every seek bumps
//! a generation number; frames from an older generation are discarded by the
//! receiver.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use velo_audio::{AudioDecoder, AudioSink};
use velo_core::{Chapter, Micros, StreamInfo, StreamKind, VideoDecoder, VideoFrame};
use velo_video::Mode;

use crate::subs::{self, Cue};

/// Frames decoded ahead of the clock. Small on purpose: memory stays low and
/// a seek never has to wait for a long queue to empty.
const AHEAD: usize = 4;
/// Compressed video read ahead while the frame queue is full, so sound keeps
/// flowing to devices that buffer a lot (Bluetooth holds 100-300 ms).
const BACKLOG: Micros = 2_000_000;
/// Decode errors in a row, with no picture between them, before the decoder is
/// given up on. One damaged spot in a file costs one.
const GIVE_UP_AFTER: u32 = 3;

type OpenDecoder = fn(&StreamInfo, Mode) -> velo_core::Result<Box<dyn VideoDecoder>>;

pub enum Command {
    Seek(Micros),
    /// Take sound from another stream; followed by a seek.
    Audio(usize, Box<AudioDecoder>),
    Stop,
}

pub enum Output {
    Frame { generation: u64, frame: VideoFrame },
    End { generation: u64 },
    /// The first decoder failed and another one took over.
    Decoder(&'static str),
    Error(String),
}

pub struct MediaInfo {
    pub video: StreamInfo,
    /// The audio stream playing at the start.
    pub audio: Option<StreamInfo>,
    /// Why the video plays without the sound it has.
    pub no_sound: Option<String>,
    /// Every audio stream, and every subtitle stream that is text.
    pub audio_tracks: Vec<StreamInfo>,
    pub subtitle_tracks: Vec<StreamInfo>,
    pub chapters: Vec<Chapter>,
    pub duration: Option<Micros>,
    pub decoder: &'static str,
    /// Video keyframe times, ascending; empty if the container has no index.
    pub keyframes: Vec<Micros>,
}

pub struct Pipeline {
    cmd: mpsc::Sender<Command>,
    pub frames: Receiver<Output>,
    /// Subtitles found in the file as it is read: (stream, cue). Apart from
    /// `frames`, so they never take the place of a picture.
    pub cues: Receiver<(usize, Cue)>,
    thread: Option<JoinHandle<()>>,
    sink: Option<AudioSink>,
    pub info: MediaInfo,
}

struct Audio {
    stream: usize,
    decoder: AudioDecoder,
    sink: AudioSink,
}

impl Pipeline {
    /// Opens the file and starts decoding. `open_audio` is given the audio
    /// sample rate and returns where to send sound (or `None` to play mute).
    /// `wake` is called after every output so the UI thread can sleep until
    /// there is something to show.
    pub fn start(
        path: PathBuf,
        mode: Mode,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with(path, mode, velo_video::open, open_audio, wake)
    }

    fn start_with(
        path: PathBuf,
        mode: Mode,
        open: OpenDecoder,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let mut demux = velo_demux::open(&path).map_err(|e| match e {
            // What exactly is wrong with it is of no use to who wants to watch.
            velo_core::Error::Malformed(why) => {
                log::warn!("{}: {why}", path.display());
                crate::lang::t().damaged.to_string()
            }
            // A web page saved under the name of a film, for one.
            velo_core::Error::Unsupported(why) => {
                log::warn!("{why}");
                crate::lang::t().no_video.to_string()
            }
            e => e.to_string(),
        })?;
        let streams = demux.streams();
        let video = streams.iter().find(|s| s.kind == StreamKind::Video).cloned().ok_or(crate::lang::t().no_video)?;
        let audio_tracks: Vec<StreamInfo> = streams.iter().filter(|s| s.kind == StreamKind::Audio).cloned().collect();
        let subtitle_tracks: Vec<StreamInfo> =
            streams.iter().filter(|s| s.kind == StreamKind::Subtitle && s.codec.is_text()).cloned().collect();
        // The default track first, then the others, until one can be decoded.
        let mut order: Vec<&StreamInfo> = audio_tracks.iter().collect();
        order.sort_by_key(|s| !s.default);
        let mut audio_info = order.first().map(|&s| s.clone());
        let mut audio = None;
        let mut no_sound = None;
        for a in order {
            match AudioDecoder::new(a) {
                Ok(dec) => {
                    audio_info = Some(a.clone());
                    no_sound = None;
                    // As it comes out: HE-AAC has twice the rate of the file.
                    let out = StreamInfo { sample_rate: dec.rate, ..a.clone() };
                    if let Some(sink) = open_audio(&out) {
                        audio = Some(Audio { stream: a.index, decoder: dec, sink });
                    }
                    break;
                }
                Err(e) => {
                    log::warn!("audio track skipped: {e}");
                    no_sound = Some(e.to_string());
                }
            }
        }
        let text_codecs: Vec<_> = subtitle_tracks.iter().map(|s| (s.index, s.codec)).collect();
        let sink = audio.as_ref().map(|a| a.sink.clone());
        let duration = demux.duration();
        let keyframes = demux.keyframes();
        let chapters = demux.chapters();

        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (cue_tx, cue_rx) = mpsc::channel();
        let (out_tx, out_rx) = mpsc::sync_channel::<Output>(AHEAD);
        // GPU decoders are bound to the thread that creates them, so the
        // decoder is opened in the decode thread and reports back.
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<&'static str, String>>(1);
        let video_for_thread = video.clone();
        let thread = std::thread::Builder::new()
            .name("velo-decode".into())
            .spawn(move || {
                let video = video_for_thread;
                let mut decoder = match open(&video, mode) {
                    Ok(d) => {
                        let _ = ready_tx.send(Ok(d.name()));
                        d
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let mut generation = 0u64;
                let mut ended = false;
                // Demuxing reached the end of the file.
                let mut eof = false;
                // Compressed video waiting for room in the frame queue, and
                // decoded pictures waiting to be handed over.
                let mut packets: std::collections::VecDeque<velo_core::Packet> = Default::default();
                let mut decoded: std::collections::VecDeque<VideoFrame> = Default::default();
                // Decoded sound waiting for room in the device buffer: pushing
                // never blocks, so pictures keep being decoded meanwhile.
                let mut sound: Option<(Vec<f32>, usize, u32, Micros)> = None;
                let mut seek_at: Option<std::time::Instant> = None;
                // Media time the user asked for; earlier audio is cut so sound
                // starts exactly where the picture does.
                // What encoders need for a start comes before 0.
                let mut audio_from: Micros = 0;
                let mut skip_until: Micros = Micros::MIN;
                // Decode errors since the last picture, the latest one, and
                // whether this file has produced any picture at all.
                let mut failures = 0u32;
                let mut last_error = String::new();
                let mut pictured = false;
                // Where playback is, to resume there with another decoder.
                let mut position: Micros = 0;
                let mut mode = mode;
                let send = |tx: &SyncSender<Output>, o: Output| {
                    let ok = tx.send(o).is_ok();
                    wake();
                    ok
                };
                let mut run = || 'run: loop {
                    // Commands first, so a seek never waits behind decoding.
                    loop {
                        let cmd = if ended {
                            // Nothing to decode: sleep until told otherwise.
                            match cmd_rx.recv_timeout(Duration::from_secs(3600)) {
                                Ok(c) => c,
                                Err(RecvTimeoutError::Timeout) => continue,
                                Err(RecvTimeoutError::Disconnected) => break 'run,
                            }
                        } else {
                            match cmd_rx.try_recv() {
                                Ok(c) => c,
                                Err(mpsc::TryRecvError::Empty) => break,
                                Err(mpsc::TryRecvError::Disconnected) => break 'run,
                            }
                        };
                        match cmd {
                            Command::Stop => break 'run,
                            Command::Audio(stream, new) => {
                                if let Some(a) = &mut audio {
                                    a.stream = stream;
                                    a.decoder = *new;
                                    a.sink.clear();
                                }
                                sound = None;
                            }
                            Command::Seek(to) => {
                                generation += 1;
                                decoder.reset();
                                if let Some(a) = &mut audio {
                                    a.decoder.reset();
                                    a.sink.clear();
                                }
                                audio_from = to;
                                position = to;
                                failures = 0;
                                skip_until = to - 100_000;
                                ended = false;
                                eof = false;
                                packets.clear();
                                decoded.clear();
                                sound = None;
                                seek_at = Some(std::time::Instant::now());
                                if let Err(e) = demux.seek(to) {
                                    log::warn!("seek failed: {e}");
                                }
                            }
                        }
                    }

                    // Hand finished pictures over without blocking: while the
                    // frame queue is full, demuxing (and so sound) carries on.
                    while let Some(frame) = decoded.pop_front() {
                        position = position.max(frame.pts);
                        match out_tx.try_send(Output::Frame { generation, frame }) {
                            Ok(()) => {
                                if let Some(t) = seek_at.take() {
                                    log::debug!("decode: first frame after seek sent in {} ms", t.elapsed().as_millis());
                                }
                                wake()
                            }
                            Err(mpsc::TrySendError::Full(Output::Frame { frame, .. })) => {
                                decoded.push_front(frame);
                                break;
                            }
                            Err(_) => break 'run,
                        }
                    }
                    let queue_full = !decoded.is_empty();
                    if !queue_full && let Some(p) = packets.pop_front() {
                        if let Err(e) = decoder.send(&p) {
                            // The decoder has reset itself and waits for the next keyframe.
                            log::warn!("{e}");
                            failures += 1;
                            last_error = e.to_string();
                        }
                        let before = decoded.len();
                        decoded.extend(std::iter::from_fn(|| decoder.receive()));
                        if decoded.len() > before {
                            failures = 0;
                            pictured = true;
                        }
                        // The GPU cannot decode this stream after all: the CPU
                        // takes over from the same place.
                        if failures >= GIVE_UP_AFTER && mode == Mode::Auto {
                            mode = Mode::Cpu;
                            failures = 0;
                            match open(&video, mode) {
                                Ok(d) => {
                                    log::warn!("switching to {}", d.name());
                                    decoder = d;
                                    if !send(&out_tx, Output::Decoder(decoder.name())) {
                                        break 'run;
                                    }
                                    if let Some(a) = &mut audio {
                                        a.decoder.reset();
                                        a.sink.clear();
                                    }
                                    audio_from = position;
                                    skip_until = position - 100_000;
                                    packets.clear();
                                    decoded.clear();
                                    sound = None;
                                    eof = false;
                                    if let Err(e) = demux.seek(position) {
                                        log::warn!("seek failed: {e}");
                                    }
                                }
                                Err(e) => log::warn!("{e}"),
                            }
                        }
                        continue;
                    }
                    let backlog = match (packets.front(), packets.back()) {
                        (Some(f), Some(l)) => l.pts - f.pts >= BACKLOG || packets.len() >= 1024,
                        _ => false,
                    };
                    if eof || backlog {
                        if queue_full {
                            // Nothing else to do: wait for room (or a seek, which drains the queue).
                            let frame = decoded.pop_front().expect("queue_full");
                            if !send(&out_tx, Output::Frame { generation, frame }) {
                                break 'run;
                            }
                            continue;
                        }
                        if eof && packets.is_empty() {
                            // The last sound may wait here for room; a seek or
                            // stop interrupts it.
                            if let Some((samples, ch, rate, pts)) = sound.take()
                                && let Some(a) = &audio
                            {
                                let _ = a.sink.push(&samples, ch, rate, pts);
                                continue;
                            }
                            decoder.drain();
                            let before = decoded.len();
                            decoded.extend(std::iter::from_fn(|| decoder.receive()));
                            pictured |= decoded.len() > before;
                            if decoded.is_empty() {
                                ended = true;
                                pictured |= failures == 0 && position > 0;
                                if !pictured && !last_error.is_empty() {
                                    let e = std::mem::take(&mut last_error);
                                    if !send(&out_tx, Output::Error(e)) {
                                        break 'run;
                                    }
                                }
                                if !send(&out_tx, Output::End { generation }) {
                                    break 'run;
                                }
                            }
                            continue;
                        }
                    }
                    if let Some((samples, ch, rate, pts)) = sound.take() {
                        let a = audio.as_ref().expect("sound implies audio");
                        if a.sink.room_frames() >= a.sink.frames_needed(samples.len() / ch.max(1), rate) {
                            let _ = a.sink.push(&samples, ch, rate, pts);
                        } else {
                            sound = Some((samples, ch, rate, pts));
                            if queue_full {
                                // Both outputs are full: sleep in the frame queue (no CPU
                                // while paused) until the picture side takes a frame.
                                let frame = decoded.pop_front().expect("queue_full");
                                if !send(&out_tx, Output::Frame { generation, frame }) {
                                    break 'run;
                                }
                            } else if packets.is_empty() {
                                // Waiting for the device to take some sound.
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            continue;
                        }
                    }
                    if eof {
                        continue;
                    }

                    match demux.read_packet() {
                        Ok(Some(p)) if p.stream == video.index => {
                            // Pictures before a seek target are decoded only to
                            // rebuild references; ones nothing refers to are skipped.
                            if p.pts < skip_until && decoder.disposable(&p) {
                                continue;
                            }
                            packets.push_back(p);
                        }
                        Ok(Some(p)) => {
                            if let Some(a) = audio.as_mut().filter(|a| a.stream == p.stream)
                                && let Some((samples, pts, ch, rate)) = a.decoder.decode(&p)
                            {
                                let (samples, pts) = trim_before(samples, pts, ch, rate, audio_from);
                                if !samples.is_empty() {
                                    sound = Some((samples.to_vec(), ch, rate, pts));
                                }
                            } else if let Some(&(_, codec)) = text_codecs.iter().find(|(i, _)| *i == p.stream)
                                && let Some(cue) = subs::cue_from_packet(codec, &p)
                            {
                                let _ = cue_tx.send((p.stream, cue));
                            }
                        }
                        Ok(None) => eof = true,
                        Err(e) => {
                            send(&out_tx, Output::Error(e.to_string()));
                            eof = true;
                        }
                    }
                };
                // A bug or a damaged file must not leave a frozen picture with no
                // explanation: report the crash and end.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut run)).is_err() {
                    let _ = out_tx.send(Output::Error("the decoder crashed on this file".into()));
                    let _ = out_tx.send(Output::End { generation });
                    wake();
                }
            })
            .map_err(|e| e.to_string())?;
        let decoder = ready_rx.recv().map_err(|_| "decode thread died".to_string())??;
        let info = MediaInfo { video, audio: audio_info, no_sound, audio_tracks, subtitle_tracks, chapters, duration, decoder, keyframes };

        Ok(Self { cmd: cmd_tx, frames: out_rx, cues: cue_rx, thread: Some(thread), sink, info })
    }

    /// Switches the sound to `stream` (an `index` from `audio_tracks`). The
    /// caller seeks afterwards, so both start again from the same place.
    pub fn set_audio(&self, stream: usize) -> Result<(), String> {
        let info = self.info.audio_tracks.iter().find(|s| s.index == stream).ok_or("no such track")?;
        if self.sink.is_none() {
            return Err("no audio device".into());
        }
        let decoder = AudioDecoder::new(info).map_err(|e| e.to_string())?;
        let _ = self.cmd.send(Command::Audio(stream, Box::new(decoder)));
        Ok(())
    }

    pub fn seek(&self, to: Micros) {
        let _ = self.cmd.send(Command::Seek(to.max(0)));
        // Unblock a decode thread waiting for room in the audio buffer.
        if let Some(s) = &self.sink {
            s.clear();
        }
    }
}

/// Drops the samples of a packet that come before `from`.
fn trim_before(samples: &[f32], pts: Micros, channels: usize, rate: u32, from: Micros) -> (&[f32], Micros) {
    if pts >= from || rate == 0 {
        return (samples, pts);
    }
    let skip_frames = ((from - pts) as i128 * rate as i128 / 1_000_000) as usize;
    let skip = (skip_frames * channels).min(samples.len());
    (&samples[skip..], from)
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.cmd.send(Command::Stop);
        if let Some(s) = &self.sink {
            s.interrupt();
        }
        if let Some(t) = self.thread.take() {
            // Drain until the thread notices the stop; it may be mid-send.
            while !t.is_finished() {
                while self.frames.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: &str = "/var/tmp/velo-fixtures/h264_high.mp4";

    fn frames_until_end(p: &Pipeline, generation: u64) -> Vec<Micros> {
        let mut pts = Vec::new();
        loop {
            match p.frames.recv_timeout(Duration::from_secs(10)).expect("pipeline stalled") {
                Output::Frame { generation: g, frame } if g == generation => pts.push(frame.pts),
                Output::End { generation: g } if g == generation => return pts,
                _ => {}
            }
        }
    }

    #[test]
    fn plays_through_and_seeks_to_a_keyframe() {
        if !std::path::Path::new(CLIP).exists() {
            eprintln!("skip: fixture missing");
            return;
        }
        let p = Pipeline::start(CLIP.into(), velo_video::Mode::Cpu, |_| None, || {}).unwrap();
        let all = frames_until_end(&p, 0);
        assert_eq!(all.len(), 150);
        assert!(all.windows(2).all(|w| w[0] < w[1]));

        // After the end the thread sleeps until a command arrives; a seek wakes it.
        p.seek(2_500_000);
        let after = frames_until_end(&p, 1);
        // GOP is 1 s: decoding restarts at the 2 s keyframe and runs to the end.
        assert_eq!(after.first().copied(), Some(2_000_000));
        assert!(after.windows(2).all(|w| w[0] < w[1]));
        // Non-reference pictures well before the target may be skipped, but
        // every picture from the target on is there.
        let expected: Vec<_> = all.iter().copied().filter(|&t| t >= 2_400_000).collect();
        let got: Vec<_> = after.iter().copied().filter(|&t| t >= 2_400_000).collect();
        assert_eq!(got, expected);
        assert!(after.len() <= 90);
    }
}

#[cfg(test)]
mod track_tests {
    use super::*;

    #[test]
    fn hands_over_subtitles_found_in_the_file() {
        for (name, tracks) in [("tracks.mkv", 2), ("tracks.mp4", 1)] {
            let path = PathBuf::from("/var/tmp/velo-fixtures").join(name);
            if !path.exists() {
                eprintln!("skip {name}: fixture missing");
                continue;
            }
            let p = Pipeline::start(path, Mode::Cpu, |_| None, || {}).unwrap();
            assert_eq!(p.info.audio_tracks.len(), 2, "{name}");
            assert_eq!(p.info.subtitle_tracks.len(), tracks, "{name}");
            while !matches!(p.frames.recv_timeout(Duration::from_secs(10)).expect("stalled"), Output::End { .. }) {}
            let first = p.info.subtitle_tracks[0].index;
            let cues: Vec<_> = p.cues.try_iter().filter(|(i, _)| *i == first).map(|(_, c)| c).collect();
            let text: Vec<_> = cues.iter().map(|c| c.text.as_str()).collect();
            assert_eq!(text, ["Salom dunyo", "Ikkinchi\nqator"], "{name}");
            // Older versions of FFmpeg start the pictures and the text of an
            // MP4 file 23 ms later, as long as AAC takes to begin.
            let near = |t: Micros, to: Micros| (t - to).abs() < 30_000;
            assert!(near(cues[0].start, 500_000) && near(cues[0].end, 2_000_000), "{name}: {:?}", cues[0]);
            // Without a sound device there is nothing to switch.
            assert!(p.set_audio(p.info.audio_tracks[1].index).is_err());
            assert!(p.set_audio(99).is_err());
        }
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;
    use velo_core::{Error, Packet};

    const CLIP: &str = "/var/tmp/velo-fixtures/h264_high.mp4";

    /// A decoder that rejects every packet.
    struct Broken;

    impl VideoDecoder for Broken {
        fn name(&self) -> &'static str {
            "broken"
        }
        fn send(&mut self, _: &Packet) -> velo_core::Result<()> {
            Err(Error::Decode("broken".into()))
        }
        fn receive(&mut self) -> Option<VideoFrame> {
            None
        }
        fn drain(&mut self) {}
        fn reset(&mut self) {}
    }

    /// Frames, new decoder names and errors until the end.
    fn run(open: OpenDecoder) -> Option<(usize, Vec<&'static str>, Vec<String>)> {
        if !std::path::Path::new(CLIP).exists() {
            eprintln!("skip: fixture missing");
            return None;
        }
        let p = Pipeline::start_with(CLIP.into(), Mode::Auto, open, |_| None, || {}).unwrap();
        let (mut frames, mut decoders, mut errors) = (0, Vec::new(), Vec::new());
        loop {
            match p.frames.recv_timeout(Duration::from_secs(10)).expect("pipeline stalled") {
                Output::Frame { .. } => frames += 1,
                Output::Decoder(d) => decoders.push(d),
                Output::Error(e) => errors.push(e),
                Output::End { .. } => return Some((frames, decoders, errors)),
            }
        }
    }

    #[test]
    fn falls_back_to_the_cpu_when_the_first_decoder_fails() {
        let open: OpenDecoder = |s, mode| match mode {
            Mode::Cpu => velo_video::open(s, mode),
            _ => Ok(Box::new(Broken)),
        };
        let Some((frames, decoders, errors)) = run(open) else { return };
        assert_eq!(frames, 150);
        assert_eq!(decoders, ["h264/cpu"]);
        assert!(errors.is_empty());
    }

    #[test]
    fn reports_a_video_no_decoder_can_show() {
        let Some((frames, _, errors)) = run(|_, _| Ok(Box::new(Broken))) else { return };
        assert_eq!(frames, 0);
        assert_eq!(errors, ["decoder: broken"]);
    }

    #[test]
    fn a_crashing_decoder_is_reported_not_left_hanging() {
        struct Crash;
        impl VideoDecoder for Crash {
            fn name(&self) -> &'static str {
                "crash"
            }
            fn send(&mut self, _: &Packet) -> velo_core::Result<()> {
                panic!("boom")
            }
            fn receive(&mut self) -> Option<VideoFrame> {
                None
            }
            fn drain(&mut self) {}
            fn reset(&mut self) {}
        }
        let Some((frames, _, errors)) = run(|_, _| Ok(Box::new(Crash))) else { return };
        assert_eq!(frames, 0);
        assert_eq!(errors.len(), 1);
    }
}

#[cfg(test)]
mod trim_tests {
    use super::trim_before;

    #[test]
    fn cuts_samples_before_the_seek_target() {
        let s: Vec<f32> = (0..20).map(|i| i as f32).collect(); // 10 stereo frames
        // 1000 Hz: one frame per ms. Packet at 0, target 3 ms -> skip 3 frames.
        let (rest, pts) = trim_before(&s, 0, 2, 1000, 3000);
        assert_eq!(pts, 3000);
        assert_eq!(rest[0], 6.0);
        let (all, _) = trim_before(&s, 5000, 2, 1000, 3000);
        assert_eq!(all.len(), 20);
    }
}

/// Opens every video under `$VELO_CHECK_DIR` the way the player does, seeks
/// around and runs to the end. Run with:
/// `VELO_CHECK_DIR=~/Videos cargo test --release -p velo check_library -- --ignored --nocapture`
#[cfg(test)]
mod library_check {
    use super::*;
    use std::sync::Mutex;

    static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Collect;

    impl log::Log for Collect {
        fn enabled(&self, m: &log::Metadata) -> bool {
            m.level() <= log::Level::Warn
        }
        fn log(&self, r: &log::Record) {
            if self.enabled(r.metadata()) {
                WARNINGS.lock().unwrap().push(r.args().to_string());
            }
        }
        fn flush(&self) {}
    }

    fn videos(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                videos(&p, out);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| ["mp4", "mkv", "webm", "mov", "m4v"].contains(&e.to_ascii_lowercase().as_str()))
            {
                out.push(p);
            }
        }
    }

    /// Up to `want` frames of `generation`; `true` if the end came first.
    fn take(p: &Pipeline, generation: u64, want: usize) -> Result<(usize, bool), String> {
        let mut n = 0;
        while n < want {
            match p.frames.recv_timeout(Duration::from_secs(20)).map_err(|e| format!("stalled: {e}"))? {
                Output::Frame { generation: g, .. } if g == generation => n += 1,
                Output::End { generation: g } if g == generation => return Ok((n, true)),
                Output::Error(e) => return Err(e),
                _ => {}
            }
        }
        Ok((n, false))
    }

    fn check(path: PathBuf) -> Result<(), String> {
        let p = Pipeline::start(path, velo_video::Mode::Auto, |_| None, || {})?;
        if take(&p, 0, 60)?.0 == 0 {
            return Err("no picture at the start".into());
        }
        let Some(d) = p.info.duration else { return Err("no duration".into()) };
        for (i, at) in [d / 4, d / 2, d / 4 * 3].into_iter().enumerate() {
            p.seek(at);
            if take(&p, i as u64 + 1, 30)?.0 == 0 {
                return Err(format!("no picture after seeking to {} s", at / 1_000_000));
            }
        }
        p.seek(d - 2_000_000);
        match take(&p, 4, 100_000)? {
            (0, _) => Err("no picture near the end".into()),
            (_, true) => Ok(()),
            _ => Err("end never reached".into()),
        }
    }

    #[test]
    #[ignore = "needs VELO_CHECK_DIR"]
    fn check_library() {
        let Some(dir) = std::env::var_os("VELO_CHECK_DIR") else { return };
        let _ = log::set_logger(&Collect);
        log::set_max_level(log::LevelFilter::Warn);
        let mut files = Vec::new();
        videos(dir.as_ref(), &mut files);
        files.sort();
        let mut bad = 0;
        for f in &files {
            WARNINGS.lock().unwrap().clear();
            let r = std::panic::catch_unwind(|| check(f.clone())).unwrap_or_else(|_| Err("panic".into()));
            let w = std::mem::take(&mut *WARNINGS.lock().unwrap());
            if r.is_err() || !w.is_empty() {
                bad += 1;
                println!("BAD {}: {r:?}; {} warnings, first: {:?}", f.display(), w.len(), w.first());
            }
        }
        println!("{} files, {bad} with problems", files.len());
        assert_eq!(bad, 0);
    }
}

/// Damaged files (cut off, or with bytes overwritten) must end or be refused:
/// no crash, no hang, no runaway memory.
#[cfg(test)]
mod damaged_files {
    use super::*;

    /// Small deterministic generator, so a failure can be reproduced by seed.
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    fn damage(original: &[u8], seed: u64) -> Vec<u8> {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut d = original.to_vec();
        match seed % 3 {
            // Cut off, as an unfinished download is.
            0 => d.truncate(rng.below(d.len())),
            // Garbage inside the media data.
            1 => {
                for _ in 0..50 {
                    let at = rng.below(d.len());
                    d[at] = rng.below(256) as u8;
                }
            }
            // Garbage in the headers and the index (both ends of the file).
            _ => {
                for _ in 0..8 {
                    let span = d.len().min(8192);
                    let at = if rng.below(2) == 0 { rng.below(span) } else { d.len() - 1 - rng.below(span) };
                    d[at] = rng.below(256) as u8;
                }
            }
        }
        d
    }

    /// Plays to the end, seeking once on the way.
    fn play(path: PathBuf, mode: Mode) -> Result<(), String> {
        let Ok(p) = Pipeline::start(path, mode, |_| None, || {}) else { return Ok(()) };
        let mut generation = 0;
        let mut frames = 0;
        loop {
            match p.frames.recv_timeout(Duration::from_secs(10)).map_err(|e| format!("hung or died: {e}"))? {
                Output::Frame { generation: g, .. } if g == generation => {
                    frames += 1;
                    if frames == 20 && generation == 0 {
                        p.seek(3_000_000);
                        generation = 1;
                    }
                    if frames > 2000 {
                        return Err("endless frames".into());
                    }
                }
                Output::End { .. } => return Ok(()),
                Output::Error(e) if e.contains("crashed") => return Err(e),
                _ => {}
            }
        }
    }

    /// Like `play`, but a decoder that never returns is reported too.
    fn play_watched(path: PathBuf, mode: Mode) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(|| play(path, mode));
            let _ = tx.send(r.unwrap_or_else(|_| Err("panic while opening".into())));
        });
        rx.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| Err("never returned".into()))
    }

    /// Plays damaged copies of one file; what went wrong, if anything.
    fn try_damaged(name: &str, mode: Mode, seeds: u64) -> Vec<String> {
        let Ok(original) = std::fs::read(format!("/var/tmp/velo-fixtures/{name}")) else {
            eprintln!("skip {name}: fixture missing");
            return Vec::new();
        };
        let dir = std::env::temp_dir().join(format!("velo-damaged-{}-{mode:?}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let mut bad = Vec::new();
        for seed in 0..seeds {
            std::fs::write(&path, damage(&original, seed)).unwrap();
            if let Err(e) = play_watched(path.clone(), mode) {
                bad.push(format!("{name} {mode:?} seed {seed}: {e}"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        bad
    }

    #[test]
    fn never_crash_or_hang() {
        // The CPU decoders also get their turn on computers with a GPU.
        const FILES: [(&str, Mode); 20] = [
            ("h264_high.mp4", Mode::Auto),
            ("h264_high.mkv", Mode::Auto),
            ("h264_base.mp4", Mode::Auto),
            ("hevc.mp4", Mode::Auto),
            ("hevc10.mkv", Mode::Auto),
            ("vp9.webm", Mode::Auto),
            ("av1.mkv", Mode::Auto),
            ("h264.ts", Mode::Auto),
            ("hevc.m2ts", Mode::Auto),
            ("h264_high.mp4", Mode::Cpu),
            ("h264_high.mkv", Mode::Cpu),
            ("h264_base.mp4", Mode::Cpu),
            ("av1.mkv", Mode::Cpu),
            ("h264.ts", Mode::Cpu),
            ("film_ac3.mkv", Mode::Cpu),
            ("film_eac3.mp4", Mode::Cpu),
            ("film_dts.ts", Mode::Cpu),
            ("film_dts.mkv", Mode::Cpu),
            ("film_flac.mp4", Mode::Cpu),
            ("film_pcm.mov", Mode::Cpu),
        ];
        let seeds: u64 = std::env::var("VELO_DAMAGE_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        // A few files at a time: enough to be quick, not so many that a slow
        // computer looks like a hang.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let bad: Vec<String> = std::thread::scope(|s| {
            let work = || {
                let mut bad = Vec::new();
                while let Some((name, mode)) = FILES.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    bad.extend(try_damaged(name, *mode, seeds));
                }
                bad
            };
            let workers: Vec<_> = (0..4).map(|_| s.spawn(work)).collect();
            workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
        });
        assert!(bad.is_empty(), "{} failures:\n{}", bad.len(), bad.join("\n"));
    }
}
