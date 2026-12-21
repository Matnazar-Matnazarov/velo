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
use velo_core::{Micros, StreamInfo, StreamKind, VideoFrame};

/// Frames decoded ahead of the clock. Small on purpose: memory stays low and
/// a seek never has to wait for a long queue to empty.
const AHEAD: usize = 4;
/// Compressed video read ahead while the frame queue is full, so sound keeps
/// flowing to devices that buffer a lot (Bluetooth holds 100-300 ms).
const BACKLOG: Micros = 2_000_000;

pub enum Command {
    Seek(Micros),
    Stop,
}

pub enum Output {
    Frame { generation: u64, frame: VideoFrame },
    End { generation: u64 },
    Error(String),
}

pub struct MediaInfo {
    pub video: StreamInfo,
    pub audio: Option<StreamInfo>,
    pub duration: Option<Micros>,
    pub decoder: &'static str,
    /// Video keyframe times, ascending; empty if the container has no index.
    pub keyframes: Vec<Micros>,
}

pub struct Pipeline {
    cmd: mpsc::Sender<Command>,
    pub frames: Receiver<Output>,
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
        mode: velo_video::Mode,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let mut demux = velo_demux::open(&path).map_err(|e| e.to_string())?;
        let streams = demux.streams();
        let video = streams.iter().find(|s| s.kind == StreamKind::Video).cloned().ok_or("no video stream")?;
        let audio_info = streams
            .iter()
            .filter(|s| s.kind == StreamKind::Audio)
            .find(|s| s.default)
            .or_else(|| streams.iter().find(|s| s.kind == StreamKind::Audio))
            .cloned();
        let mut audio = None;
        if let Some(a) = &audio_info {
            match AudioDecoder::new(a) {
                Ok(dec) => {
                    if let Some(sink) = open_audio(a) {
                        audio = Some(Audio { stream: a.index, decoder: dec, sink });
                    }
                }
                Err(e) => log::warn!("audio disabled: {e}"),
            }
        }
        let sink = audio.as_ref().map(|a| a.sink.clone());
        let duration = demux.duration();
        let keyframes = demux.keyframes();

        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (out_tx, out_rx) = mpsc::sync_channel::<Output>(AHEAD);
        // GPU decoders are bound to the thread that creates them, so the
        // decoder is opened in the decode thread and reports back.
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<&'static str, String>>(1);
        let video_for_thread = video.clone();
        let thread = std::thread::Builder::new()
            .name("velo-decode".into())
            .spawn(move || {
                let video = video_for_thread;
                let mut decoder = match velo_video::open(&video, mode) {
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
                let mut audio_from: Micros = Micros::MIN;
                let mut skip_until: Micros = Micros::MIN;
                let send = |tx: &SyncSender<Output>, o: Output| {
                    let ok = tx.send(o).is_ok();
                    wake();
                    ok
                };
                'run: loop {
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
                            Command::Seek(to) => {
                                generation += 1;
                                decoder.reset();
                                if let Some(a) = &mut audio {
                                    a.decoder.reset();
                                    a.sink.clear();
                                }
                                audio_from = to;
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
                        }
                        decoded.extend(std::iter::from_fn(|| decoder.receive()));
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
                            decoder.drain();
                            decoded.extend(std::iter::from_fn(|| decoder.receive()));
                            if decoded.is_empty() {
                                ended = true;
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
                            }
                        }
                        Ok(None) => eof = true,
                        Err(e) => {
                            send(&out_tx, Output::Error(e.to_string()));
                            eof = true;
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let decoder = ready_rx.recv().map_err(|_| "decode thread died".to_string())??;
        let info = MediaInfo { video, audio: audio_info, duration, decoder, keyframes };

        Ok(Self { cmd: cmd_tx, frames: out_rx, thread: Some(thread), sink, info })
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
