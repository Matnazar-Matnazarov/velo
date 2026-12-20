//! Decode thread: reads packets and turns video packets into frames.
//!
//! The thread blocks on a bounded channel when the player is far enough
//! ahead, so it uses no CPU while paused. Every seek bumps a generation
//! number; frames from an older generation are discarded by the receiver.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Duration;

use kino_core::{Micros, StreamInfo, StreamKind, VideoFrame};

/// Frames decoded ahead of the clock. Small on purpose: memory stays low and
/// a seek never has to wait for a long queue to empty.
const AHEAD: usize = 4;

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
    pub duration: Option<Micros>,
    pub decoder: &'static str,
}

pub struct Pipeline {
    cmd: mpsc::Sender<Command>,
    pub frames: Receiver<Output>,
    thread: Option<JoinHandle<()>>,
    pub info: MediaInfo,
}

impl Pipeline {
    /// Opens the file and starts decoding. `wake` is called after every
    /// output so the UI thread can sleep until there is something to show.
    pub fn start(path: PathBuf, mode: kino_video::Mode, wake: impl Fn() + Send + 'static) -> Result<Self, String> {
        let mut demux = kino_demux::open(&path).map_err(|e| e.to_string())?;
        let video = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .cloned()
            .ok_or("no video stream")?;
        let mut decoder = kino_video::open(&video, mode).map_err(|e| e.to_string())?;
        let info = MediaInfo { video: video.clone(), duration: demux.duration(), decoder: decoder.name() };

        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (out_tx, out_rx) = mpsc::sync_channel::<Output>(AHEAD);
        let thread = std::thread::Builder::new()
            .name("kino-decode".into())
            .spawn(move || {
                let mut generation = 0u64;
                let mut ended = false;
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
                                ended = false;
                                if let Err(e) = demux.seek(to) {
                                    log::warn!("seek failed: {e}");
                                }
                            }
                        }
                    }

                    match demux.read_packet() {
                        Ok(Some(p)) if p.stream == video.index => {
                            if let Err(e) = decoder.send(&p) {
                                // The decoder has reset itself and waits for the next keyframe.
                                log::warn!("{e}");
                            }
                        }
                        Ok(Some(_)) => continue,
                        Ok(None) => {
                            decoder.drain();
                            ended = true;
                        }
                        Err(e) => {
                            send(&out_tx, Output::Error(e.to_string()));
                            decoder.drain();
                            ended = true;
                        }
                    }
                    while let Some(frame) = decoder.receive() {
                        if !send(&out_tx, Output::Frame { generation, frame }) {
                            break 'run;
                        }
                    }
                    if ended && !send(&out_tx, Output::End { generation }) {
                        break 'run;
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self { cmd: cmd_tx, frames: out_rx, thread: Some(thread), info })
    }

    pub fn seek(&self, to: Micros) {
        let _ = self.cmd.send(Command::Seek(to.max(0)));
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.cmd.send(Command::Stop);
        // Unblock a thread waiting on a full channel.
        while self.frames.try_recv().is_ok() {}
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

    const CLIP: &str = "/var/tmp/kino-fixtures/h264_high.mp4";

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
        let p = Pipeline::start(CLIP.into(), kino_video::Mode::Cpu, || {}).unwrap();
        let all = frames_until_end(&p, 0);
        assert_eq!(all.len(), 150);
        assert!(all.windows(2).all(|w| w[0] < w[1]));

        // After the end the thread sleeps until a command arrives; a seek wakes it.
        p.seek(2_500_000);
        let after = frames_until_end(&p, 1);
        // GOP is 1 s: decoding restarts at the 2 s keyframe and runs to the end.
        assert_eq!(after.first().copied(), Some(2_000_000));
        assert_eq!(after.len(), 90);
    }
}
