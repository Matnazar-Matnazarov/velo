//! Decode thread: reads packets, turns video packets into frames and audio
//! packets into samples for the sound device.
//!
//! The thread blocks when it is far enough ahead (a bounded frame channel,
//! a bounded audio buffer), so it uses no CPU while paused. Every seek bumps
//! a generation number; frames from an older generation are discarded by the
//! receiver.
//!
//! When the computer is too slow for a file, sound goes first, because gaps in
//! it hurt most, and pictures are left out until the rest is on time again.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use velo_audio::{AudioDecoder, AudioSink};
use velo_core::{
    Chapter, Demuxer, Error, Micros, Packet, Playhead, StreamInfo, StreamKind, VideoDecoder, VideoFrame,
};
use velo_demux::{Net, Stream};
use velo_subs::{Cue, Packets};
use velo_video::Mode;

use crate::lang::{fill, t};

/// Frames decoded ahead of the clock. Small on purpose: memory stays low and
/// a seek never has to wait for a long queue to empty.
const AHEAD: usize = 4;
/// Compressed video read ahead while the frame queue is full, so sound keeps
/// flowing to devices that buffer a lot (Bluetooth holds 100-300 ms).
const BACKLOG: Micros = 2_000_000;
/// Decode errors in a row, with no picture between them, before the decoder is
/// given up on. One damaged spot in a file costs one.
const GIVE_UP_AFTER: u32 = 3;
/// Pictures this late are not decoded if no other needs them.
const LATE: Micros = 100_000;
/// Pictures this late are given up, along with all up to the next keyframe if
/// that is due as well.
const LOST: Micros = 300_000;
/// A pause in the sound is taken for real if the pictures go on at least up to
/// this long before its end. Otherwise its end has a wrong time.
const PLAUSIBLE: Micros = 10_000_000;

type OpenDecoder = fn(&StreamInfo, Mode) -> velo_core::Result<Box<dyn VideoDecoder>>;

pub enum Command {
    Seek(Micros),
    /// Take sound from another stream; followed by a seek.
    Audio(usize, Box<AudioDecoder>, AudioSink),
    /// There is nothing to play sound on any more.
    Silence,
    Stop,
}

pub enum Output {
    Frame { generation: u64, frame: VideoFrame },
    End { generation: u64 },
    /// The first decoder failed and another one took over.
    Decoder(&'static str),
    Error(String),
    /// The network is gone, and nothing more comes until the next seek.
    Lost { generation: u64, why: String },
}

pub struct MediaInfo {
    pub video: StreamInfo,
    /// The audio stream playing at the start.
    pub audio: Option<StreamInfo>,
    /// Why the video plays without the sound it has.
    pub no_sound: Option<String>,
    /// Every audio stream, and every subtitle stream that can be shown.
    pub audio_tracks: Vec<StreamInfo>,
    pub subtitle_tracks: Vec<StreamInfo>,
    pub chapters: Vec<Chapter>,
    /// Where in the file the fonts of the subtitles are, and their lengths.
    pub fonts: Vec<(u64, u64)>,
    pub duration: Option<Micros>,
    pub decoder: &'static str,
    /// Video keyframe times, ascending; empty if the container has no index.
    pub keyframes: Vec<Micros>,
}

/// A video that is open. On the network this takes a while.
pub struct Media {
    demux: Box<dyn Demuxer>,
    pub net: Option<Net>,
}

impl Media {
    pub fn open(path: &Path) -> Result<Self, String> {
        let (demux, net) = velo_demux::open_media(path).map_err(|e| explain(path, e))?;
        // How much of it is loaded ahead depends on what a second takes.
        if let Some(Net::File(s)) = &net
            && let (Some(len), Some(d)) = (s.len(), demux.duration().filter(|d| *d > 0))
        {
            s.set_rate((len as u128 * 1_000_000 / d as u128) as u64);
        }
        Ok(Self { demux, net })
    }

    /// The contents of the fonts in a video on the network, which cannot be
    /// read by whoever draws the subtitles.
    pub fn load_fonts(stream: &Stream, places: &[(u64, u64)]) -> Vec<Arc<[u8]>> {
        const MOST: u64 = 64 << 20;
        let mut left = MOST;
        let read = |&(at, len): &(u64, u64)| {
            left = left.checked_sub(len)?;
            let mut b = vec![0; len as usize];
            (stream.read_at(&mut b, at).ok()? == b.len()).then(|| b.into())
        };
        places.iter().filter_map(read).collect()
    }
}

/// What is wrong, in words that help who wants to watch.
fn explain(path: &Path, e: Error) -> String {
    use std::io::ErrorKind;
    log::warn!("{}: {e}", crate::library::name(path));
    let remote = velo_demux::address(path).is_some();
    match e {
        Error::Malformed(_) => t().damaged.to_string(),
        Error::Unsupported(e) if e.starts_with("protected") => t().protected.to_string(),
        // A web page saved under the name of a film, for one.
        Error::Unsupported(_) => t().no_video.to_string(),
        Error::Io(e) if remote => match e.kind() {
            ErrorKind::NotFound => t().not_there.to_string(),
            ErrorKind::PermissionDenied => t().not_let_in.to_string(),
            _ => fill(t().no_connection, &[&e]),
        },
        Error::Io(e) => e.to_string(),
        e => e.to_string(),
    }
}

pub struct Pipeline {
    cmd: mpsc::Sender<Command>,
    pub frames: Receiver<Output>,
    /// Subtitles found in the file as it is read: (stream, cue). Apart from
    /// `frames`, so they never take the place of a picture.
    pub cues: Receiver<(usize, Cue)>,
    thread: Option<JoinHandle<()>>,
    sink: Option<AudioSink>,
    /// Told by the clock where playback is.
    pub playhead: Arc<Playhead>,
    /// Where decoding started.
    pub from: Micros,
    pub info: MediaInfo,
    /// If it comes from the network.
    pub net: Option<Net>,
}

struct Audio {
    stream: usize,
    decoder: AudioDecoder,
    sink: AudioSink,
}

impl Pipeline {
    /// Opens the file and starts decoding at `from`.
    pub fn start(
        path: PathBuf,
        mode: Mode,
        from: Micros,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::play(Media::open(&path)?, mode, from, open_audio, wake)
    }

    /// Starts decoding at `from`. `open_audio` is given the audio
    /// sample rate and returns where to send sound (or `None` to play mute).
    /// `wake` is called after every output so the UI thread can sleep until
    /// there is something to show.
    pub fn play(
        media: Media,
        mode: Mode,
        from: Micros,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        Self::play_with(media, mode, from, velo_video::open, open_audio, wake)
    }

    fn play_with(
        media: Media,
        mode: Mode,
        from: Micros,
        open: OpenDecoder,
        open_audio: impl FnOnce(&StreamInfo) -> Option<AudioSink>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let Media { mut demux, net } = media;
        let streams = demux.streams();
        let video = streams.iter().find(|s| s.kind == StreamKind::Video).cloned().ok_or(t().no_video)?;
        let audio_tracks: Vec<StreamInfo> = streams.iter().filter(|s| s.kind == StreamKind::Audio).cloned().collect();
        let subtitle_tracks: Vec<StreamInfo> =
            streams.iter().filter(|s| s.kind == StreamKind::Subtitle && s.codec.is_subtitle()).cloned().collect();
        // The default track first, then the others, until one can be decoded.
        let mut order: Vec<&StreamInfo> = audio_tracks.iter().collect();
        order.sort_by_key(|s| !s.default);
        let mut audio_info = order.first().map(|&s| s.clone());
        let mut audio = None;
        let mut no_sound = None;
        for a in order {
            match AudioDecoder::new(a) {
                Ok(mut dec) => {
                    audio_info = Some(a.clone());
                    no_sound = None;
                    // As it comes out: HE-AAC has twice the rate of the file.
                    let out = StreamInfo { sample_rate: dec.rate, ..a.clone() };
                    if let Some(sink) = open_audio(&out) {
                        dec.speakers = sink.speakers();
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
        let subtitles = subtitle_tracks.iter().map(|s| (s.index, Packets::new(s.codec, &s.extradata))).collect();
        let sink = audio.as_ref().map(|a| a.sink.clone());
        let duration = demux.duration();
        let keyframes = demux.keyframes();
        let (chapters, fonts) = (demux.chapters(), demux.fonts());

        // The file may have changed since it was left there.
        let from = duration.map_or(from, |d| from.min(d - 1)).max(0);

        let (cmd_tx, commands) = mpsc::channel::<Command>();
        let (cues, cue_rx) = mpsc::channel();
        let (out, out_rx) = mpsc::sync_channel::<Output>(AHEAD);
        let playhead = Arc::new(Playhead::default());
        // GPU decoders are bound to the thread that creates them, so the
        // decoder is opened in the decode thread and reports back.
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<&'static str, String>>(1);
        let (track, head, loads) = (video.clone(), playhead.clone(), net.clone());
        let thread = std::thread::Builder::new()
            .name("velo-decode".into())
            .spawn(move || {
                let decoder = match open(&track, mode) {
                    Ok(d) => {
                        let _ = ready_tx.send(Ok(d.name()));
                        d
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };
                // After the answer: on the network this takes a while.
                if from > 0
                    && let Err(e) = demux.seek(from)
                {
                    log::warn!("seek failed: {e}");
                }
                let mut worker = Worker {
                    demux,
                    net: loads,
                    video: track,
                    open,
                    mode,
                    decoder,
                    audio,
                    subtitles,
                    playhead: head,
                    commands,
                    out,
                    cues,
                    wake,
                    generation: 0,
                    place: Place::at(from),
                    failures: 0,
                    last_error: String::new(),
                    pictured: false,
                };
                // A bug or a damaged file must not leave a frozen picture with no
                // explanation: report the crash and end.
                let run = std::panic::AssertUnwindSafe(|| while worker.step().is_ok() {});
                if std::panic::catch_unwind(run).is_err() {
                    let _ = worker.out.send(Output::Error("the decoder crashed on this file".into()));
                    let _ = worker.out.send(Output::End { generation: worker.generation });
                    (worker.wake)();
                }
            })
            .map_err(|e| e.to_string())?;
        let decoder = ready_rx.recv().map_err(|_| "decode thread died".to_string())??;
        let info = MediaInfo {
            video,
            audio: audio_info,
            no_sound,
            audio_tracks,
            subtitle_tracks,
            chapters,
            fonts,
            duration,
            decoder,
            keyframes,
        };

        Ok(Self {
            cmd: cmd_tx,
            frames: out_rx,
            cues: cue_rx,
            thread: Some(thread),
            sink,
            playhead,
            from,
            info,
            net,
        })
    }

    /// Switches the sound to `stream` (an `index` from `audio_tracks`). The
    /// caller seeks afterwards, so both start again from the same place.
    pub fn set_audio(&self, stream: usize) -> Result<(), String> {
        let info = self.info.audio_tracks.iter().find(|s| s.index == stream).ok_or("no such track")?;
        let sink = self.sink.clone().ok_or("no audio device")?;
        let mut decoder = AudioDecoder::new(info).map_err(|e| e.to_string())?;
        decoder.speakers = sink.speakers();
        let _ = self.cmd.send(Command::Audio(stream, Box::new(decoder), sink));
        Ok(())
    }

    /// Sends the sound to `sink` from the next `set_audio` on, or nowhere from
    /// now on.
    pub fn set_sink(&mut self, sink: Option<AudioSink>) {
        if sink.is_none() {
            let _ = self.cmd.send(Command::Silence);
        }
        if let Some(old) = std::mem::replace(&mut self.sink, sink) {
            old.interrupt();
        }
    }

    pub fn seek(&self, to: Micros) {
        // Nothing the decode thread does from now on is late.
        self.playhead.forget();
        // What the thread may be waiting for is of no use any more.
        if let Some(n) = &self.net {
            n.stop();
        }
        let _ = self.cmd.send(Command::Seek(to.max(0)));
        // Unblock a decode thread waiting for room in the audio buffer.
        if let Some(s) = &self.sink {
            s.clear();
        }
    }
}

/// The player is gone or wants the thread to end.
struct Stopped;

type Step = Result<(), Stopped>;

/// Decoded sound waiting for room in the device buffer: pushing never blocks,
/// so pictures keep being decoded meanwhile. The samples are in the decoder.
struct Sound {
    /// Samples at the start that are not to be heard.
    skip: usize,
    channels: usize,
    rate: u32,
    pts: Micros,
}

/// What is only of use until the next seek.
struct Place {
    /// Media time asked for. Earlier audio is cut, so sound starts exactly
    /// where the picture does.
    from: Micros,
    /// Pictures before this are only decoded for others that need them. What
    /// encoders need for a start comes before 0, so there is no such time there.
    skip_until: Micros,
    /// Everything is read, and everything is handed over.
    eof: bool,
    ended: bool,
    /// Compressed video waiting for room in the frame queue, and decoded
    /// pictures waiting to be handed over.
    packets: VecDeque<Packet>,
    decoded: VecDeque<VideoFrame>,
    /// The time of the last picture that was decoded.
    last: Micros,
    sound: Option<Sound>,
    /// Where playback is, to resume there with another decoder.
    position: Micros,
    /// The latest time of a picture read so far.
    newest: Micros,
    /// When it started, until the first picture is out.
    since: Option<Instant>,
}

impl Place {
    fn at(from: Micros) -> Self {
        Self {
            from,
            skip_until: if from > 0 { from - 100_000 } else { Micros::MIN },
            eof: false,
            ended: false,
            packets: VecDeque::new(),
            decoded: VecDeque::new(),
            last: Micros::MIN,
            sound: None,
            position: from,
            newest: from,
            since: Some(Instant::now()),
        }
    }
}

/// All the decode thread has.
struct Worker<W: Fn()> {
    demux: Box<dyn Demuxer>,
    net: Option<Net>,
    video: StreamInfo,
    open: OpenDecoder,
    mode: Mode,
    decoder: Box<dyn VideoDecoder>,
    audio: Option<Audio>,
    /// The streams of subtitles.
    subtitles: Vec<(usize, Packets)>,
    playhead: Arc<Playhead>,
    commands: Receiver<Command>,
    out: SyncSender<Output>,
    cues: mpsc::Sender<(usize, Cue)>,
    wake: W,
    generation: u64,
    place: Place,
    /// Decode errors since the last picture, the latest one, and whether this
    /// file has produced any picture at all.
    failures: u32,
    last_error: String,
    pictured: bool,
}

impl<W: Fn()> Worker<W> {
    /// Does the most urgent thing there is, or sleeps until there is one.
    fn step(&mut self) -> Step {
        // Commands first, so a seek never waits behind decoding.
        self.obey()?;
        self.hand_over()?;
        let sound_waits = !self.push_sound();
        // Pictures cannot be taken now. Reading goes on, for the sound.
        let full = !self.place.decoded.is_empty();
        let may_read = !sound_waits && !self.place.eof && !self.read_enough();
        if !full && !self.place.packets.is_empty() && !(may_read && self.needs_sound()) {
            return self.decode();
        }
        if may_read {
            return self.read();
        }
        if full {
            // Nothing else to do: wait for room (or a seek, which drains the queue).
            let frame = self.place.decoded.pop_front().expect("full");
            return self.send(Output::Frame { generation: self.generation, frame });
        }
        if sound_waits {
            let a = self.audio.as_ref().expect("sound implies audio");
            // A seek or a stop ends this at once.
            a.sink.wait_for_room(Duration::from_millis(500));
            return Ok(());
        }
        self.finish()
    }

    fn send(&self, o: Output) -> Step {
        let sent = self.out.send(o);
        (self.wake)();
        sent.map_err(|_| Stopped)
    }

    /// Does what the player has asked for in the meantime.
    fn obey(&mut self) -> Step {
        loop {
            let command = if self.place.ended {
                // Nothing to decode: sleep until told otherwise.
                match self.commands.recv_timeout(Duration::from_secs(3600)) {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return Err(Stopped),
                }
            } else {
                match self.commands.try_recv() {
                    Ok(c) => c,
                    Err(TryRecvError::Empty) => return Ok(()),
                    Err(TryRecvError::Disconnected) => return Err(Stopped),
                }
            };
            match command {
                Command::Stop => return Err(Stopped),
                Command::Audio(stream, decoder, sink) => {
                    sink.clear();
                    self.audio = Some(Audio { stream, decoder: *decoder, sink });
                    self.place.sound = None;
                }
                Command::Silence => {
                    self.audio = None;
                    self.place.sound = None;
                }
                Command::Seek(to) => {
                    self.generation += 1;
                    self.failures = 0;
                    self.decoder.reset();
                    if let Some(n) = &self.net {
                        n.go_on();
                    }
                    self.go_to(to);
                }
            }
        }
    }

    /// Goes on from `to`; the decoder is ready for that already.
    fn go_to(&mut self, to: Micros) {
        if let Some(a) = &mut self.audio {
            a.decoder.reset();
            a.sink.clear();
        }
        for (stream, packets) in &mut self.subtitles {
            for cue in packets.leave(self.place.newest) {
                let _ = self.cues.send((*stream, cue));
            }
        }
        self.place = Place::at(to);
        if let Err(e) = self.demux.seek(to) {
            log::warn!("seek failed: {e}");
        }
    }

    /// Hands finished pictures over as far as there is room, without waiting.
    fn hand_over(&mut self) -> Step {
        while let Some(frame) = self.place.decoded.pop_front() {
            self.place.position = self.place.position.max(frame.pts);
            match self.out.try_send(Output::Frame { generation: self.generation, frame }) {
                Ok(()) => {
                    if let Some(t) = self.place.since.take() {
                        log::debug!("decode: first frame sent after {} ms", t.elapsed().as_millis());
                    }
                    (self.wake)();
                }
                Err(TrySendError::Full(Output::Frame { frame, .. })) => {
                    self.place.decoded.push_front(frame);
                    break;
                }
                Err(_) => return Err(Stopped),
            }
        }
        Ok(())
    }

    /// Enough compressed video is waiting, counted from what is played now if
    /// decoding is behind that.
    fn read_enough(&self) -> bool {
        let Some(first) = self.place.packets.front() else { return false };
        let from = first.pts + self.playhead.past(first.pts);
        // Some files have the sound of a moment long after its pictures.
        let most = if self.needs_sound() { 5 * BACKLOG } else { BACKLOG };
        self.place.newest - from >= most || self.place.packets.len() >= 1024
    }

    /// The device is about to run out of sound: that comes before pictures,
    /// once there is one to look at.
    fn needs_sound(&self) -> bool {
        self.place.since.is_none() && self.audio.as_ref().is_some_and(|a| a.sink.runs_low())
    }

    /// Passes on the sound that waits, if there is any and the device has room
    /// for it. `false` if it still waits.
    fn push_sound(&mut self) -> bool {
        let (Some(s), Some(a)) = (&self.place.sound, &self.audio) else { return true };
        // Where silence would start from if the device has none left.
        let now = match self.playhead.now() {
            Some((pos, true)) => pos + a.sink.delay(),
            Some((pos, false)) => pos,
            None => self.place.from,
        };
        let believed = s.pts <= self.place.newest + PLAUSIBLE;
        if believed && !a.sink.bridge(s.pts, now.max(self.place.from)) {
            return false;
        }
        let samples = &a.decoder.samples()[s.skip..];
        if !a.sink.takes(samples.len() / s.channels.max(1), s.rate) {
            return false;
        }
        let _ = a.sink.push(samples, s.channels, s.rate, s.pts);
        self.place.sound = None;
        true
    }

    /// Decodes the next packet of the picture, unless it is too late for it.
    fn decode(&mut self) -> Step {
        let Some(p) = self.place.packets.pop_front() else { return Ok(()) };
        let late = self.playhead.past(p.pts);
        if late > LOST
            && let Some(i) = self.place.packets.iter().rposition(|p| p.keyframe && self.playhead.past(p.pts) > 0)
        {
            log::debug!("{} ms behind: going on at the next keyframe", late / 1000);
            self.place.packets.drain(..i);
            self.decoder.reset();
            return Ok(());
        }
        if late > LATE && self.decoder.disposable(&p) {
            return Ok(());
        }
        if let Err(e) = self.decoder.send(&p) {
            // The decoder has reset itself and waits for the next keyframe.
            log::warn!("{e}");
            self.failures += 1;
            self.last_error = e.to_string();
        }
        if self.collect() {
            self.failures = 0;
        }
        if self.failures >= GIVE_UP_AFTER && self.mode == Mode::Auto {
            return self.change_decoder();
        }
        Ok(())
    }

    /// Takes what the decoder has finished; `false` if that is nothing.
    fn collect(&mut self) -> bool {
        let before = self.place.decoded.len();
        let place = &mut self.place;
        // A piece that came too slowly comes again in a lower quality, from its
        // start on. Times in other files may start anew.
        let once = matches!(self.net, Some(Net::Pieces(_)));
        place.decoded.extend(std::iter::from_fn(|| self.decoder.receive()).filter(|f| {
            let is_new = !once || f.pts > place.last;
            place.last = f.pts.max(place.last);
            is_new
        }));
        let new = self.place.decoded.len() > before;
        self.pictured |= new;
        new
    }

    /// The GPU cannot decode this stream after all: the CPU takes over from the
    /// same place.
    fn change_decoder(&mut self) -> Step {
        self.mode = Mode::Cpu;
        self.failures = 0;
        match (self.open)(&self.video, self.mode) {
            Ok(d) => {
                log::warn!("switching to {}", d.name());
                self.decoder = d;
                self.send(Output::Decoder(self.decoder.name()))?;
                self.go_to(self.place.position);
            }
            Err(e) => log::warn!("{e}"),
        }
        Ok(())
    }

    /// Reads the next packet of the file.
    fn read(&mut self) -> Step {
        let read = self.demux.read_packet();
        // Whatever was read while a seek is on its way may be cut short.
        if !matches!(read, Ok(Some(_))) && self.net.as_ref().is_some_and(Net::is_stopped) {
            return Ok(());
        }
        let p = match read {
            Ok(Some(p)) => p,
            Ok(None) => {
                self.place.eof = true;
                return Ok(());
            }
            Err(e) => {
                self.place.eof = true;
                if self.net.as_ref().is_some_and(|n| n.broken().is_some()) {
                    return Ok(());
                }
                return self.send(Output::Error(e.to_string()));
            }
        };
        if p.stream == self.video.index {
            self.place.newest = self.place.newest.max(p.pts);
            // Pictures before a seek target are decoded only to rebuild
            // references; ones nothing refers to are skipped.
            if p.pts >= self.place.skip_until || !self.decoder.disposable(&p) {
                self.place.packets.push_back(p);
            }
        } else if let Some(a) = self.audio.as_mut().filter(|a| a.stream == p.stream) {
            if let Some((samples, pts, channels, rate)) = a.decoder.decode(&p) {
                let (skip, pts) = trim_before(samples.len(), pts, channels, rate, self.place.from);
                if skip < samples.len() {
                    self.place.sound = Some(Sound { skip, channels, rate, pts });
                }
            }
        } else if let Some((_, packets)) = self.subtitles.iter_mut().find(|(i, _)| *i == p.stream) {
            for cue in packets.read(&p) {
                let _ = self.cues.send((p.stream, cue));
            }
        }
        Ok(())
    }

    /// Everything is read and decoded: gets the last pictures out of the
    /// decoder, then says that this was the end.
    fn finish(&mut self) -> Step {
        self.decoder.drain();
        if self.collect() {
            return Ok(());
        }
        self.place.ended = true;
        if let Some(why) = self.net.as_ref().and_then(Net::broken) {
            return self.send(Output::Lost { generation: self.generation, why });
        }
        self.pictured |= self.failures == 0 && self.place.position > 0;
        if !self.pictured && !self.last_error.is_empty() {
            let e = std::mem::take(&mut self.last_error);
            self.send(Output::Error(e))?;
        }
        self.send(Output::End { generation: self.generation })
    }
}

/// How many of `len` samples starting at `pts` come before `from`, and the time
/// the rest starts at.
fn trim_before(len: usize, pts: Micros, channels: usize, rate: u32, from: Micros) -> (usize, Micros) {
    if pts >= from || rate == 0 {
        return (0, pts);
    }
    let frames = ((from - pts) as i128 * rate as i128 / 1_000_000) as usize;
    (frames.saturating_mul(channels).min(len), from)
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        if let Some(n) = &self.net {
            n.stop();
        }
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
        let p = Pipeline::start(CLIP.into(), velo_video::Mode::Cpu, 0, |_| None, || {}).unwrap();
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
            let p = Pipeline::start(path, Mode::Cpu, 0, |_| None, || {}).unwrap();
            assert_eq!(p.info.audio_tracks.len(), 2, "{name}");
            assert_eq!(p.info.subtitle_tracks.len(), tracks, "{name}");
            while !matches!(p.frames.recv_timeout(Duration::from_secs(10)).expect("stalled"), Output::End { .. }) {}
            let first = p.info.subtitle_tracks[0].index;
            let cues: Vec<_> = p.cues.try_iter().filter(|(i, _)| *i == first).map(|(_, c)| c).collect();
            let text: Vec<_> = cues.iter().map(|c| c.words()).collect();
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
mod picture_subtitle_tests {
    use super::*;
    use velo_subs::Subtitles;

    /// Those of the only track, from `from` to the end.
    fn subtitles(name: &str, from: Micros) -> Option<Subtitles> {
        let path = PathBuf::from("/var/tmp/velo-fixtures").join(name);
        if !path.exists() {
            eprintln!("skip {name}: fixture missing");
            return None;
        }
        let p = Pipeline::start(path, Mode::Cpu, from, |_| None, || {}).unwrap();
        assert_eq!(p.info.subtitle_tracks.len(), 1, "{name}");
        while !matches!(p.frames.recv_timeout(Duration::from_secs(10)).expect("stalled"), Output::End { .. }) {}
        let mut subs = Subtitles::pictures(name.into());
        p.cues.try_iter().for_each(|(_, c)| subs.add(c));
        Some(subs)
    }

    const CLIPS: [&str; 5] = ["pgs.mkv", "pgs.m2ts", "vobsub.mkv", "vobsub.vob", "dvbsub.ts"];

    #[test]
    fn come_and_go_in_time() {
        for name in CLIPS {
            let Some(subs) = subtitles(name, 0) else { continue };
            let on: Vec<bool> = [250, 700, 1800, 2300, 3200, 4300, 4700].map(|t| subs.any(t * 1000)).into();
            assert_eq!(on, [false, true, true, false, true, true, false], "{name}");
        }
    }

    #[test]
    fn are_there_after_a_seek_into_them() {
        for name in CLIPS {
            let Some(subs) = subtitles(name, 1_600_000) else { continue };
            assert!(subs.any(1_700_000) && !subs.any(2_300_000) && subs.any(3_300_000), "{name}");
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
        let media = Media::open(Path::new(CLIP)).unwrap();
        let p = Pipeline::play_with(media, Mode::Auto, 0, open, |_| None, || {}).unwrap();
        let (mut frames, mut decoders, mut errors) = (0, Vec::new(), Vec::new());
        loop {
            match p.frames.recv_timeout(Duration::from_secs(10)).expect("pipeline stalled") {
                Output::Frame { .. } => frames += 1,
                Output::Decoder(d) => decoders.push(d),
                Output::Error(e) | Output::Lost { why: e, .. } => errors.push(e),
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

/// A video on a server that is not always there.
#[cfg(test)]
mod network_tests {
    use super::*;
    use velo_net::testing::{Server, Way};

    const CLIP: &str = "/var/tmp/velo-fixtures/h264_1080p_30s.mp4";

    fn next(p: &Pipeline) -> Output {
        p.frames.recv_timeout(Duration::from_secs(10)).expect("pipeline stalled")
    }

    /// The time of the next picture after a seek.
    fn picture(p: &Pipeline, wanted: u64) -> Micros {
        loop {
            match next(p) {
                Output::Frame { generation, frame } if generation == wanted => return frame.pts,
                Output::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }

    #[test]
    fn a_seek_does_not_wait_for_what_was_asked_before() {
        let Ok(film) = std::fs::read(CLIP) else { return };
        let server = Server::of(film, Way { silent: 12 << 20..22 << 20, ..Way::default() });
        let media = Media::open(server.url("/film.bin").to_string().as_ref()).unwrap();
        let p = Pipeline::play(media, Mode::Cpu, 0, |_| None, || {}).unwrap();
        assert_eq!(picture(&p, 0), 0);
        // Nothing comes from behind the middle: it waits there.
        p.seek(28_000_000);
        std::thread::sleep(Duration::from_millis(100));
        let began = Instant::now();
        p.seek(5_000_000);
        assert!((0..=5_000_000).contains(&picture(&p, 2)));
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
        p.seek(28_000_000);
        std::thread::sleep(Duration::from_millis(50));
        let began = Instant::now();
        drop(p);
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    }

    #[test]
    fn a_lost_network_is_no_end_and_can_come_back() {
        let Ok(film) = std::fs::read(CLIP) else { return };
        let server = Server::of(film, Way::default());
        let media = Media::open(server.url("/film.bin").to_string().as_ref()).unwrap();
        let net = media.net.clone().unwrap();
        let p = Pipeline::play(media, Mode::Cpu, 0, |_| None, || {}).unwrap();
        assert_eq!(picture(&p, 0), 0);
        server.set_gone(true);
        p.seek(28_000_000);
        loop {
            match next(&p) {
                Output::Lost { generation: 1, .. } => break,
                Output::End { .. } | Output::Error(_) => panic!("not the end"),
                _ => {}
            }
        }
        assert!(net.broken().is_some());
        server.set_gone(false);
        p.seek(28_000_000);
        assert!((27_000_000..=28_000_000).contains(&picture(&p, 2)));
    }

    /// A server with a film in pieces, if there is such a clip.
    fn pieces(folder: &str) -> Option<Server> {
        let files = std::fs::read_dir(format!("/var/tmp/velo-fixtures/hls/{folder}")).ok()?;
        let server = Server::new(0, Way::default());
        for f in files.flatten() {
            server.put(&format!("/{}", f.file_name().to_string_lossy()), std::fs::read(f.path()).unwrap());
        }
        Some(server)
    }

    /// A piece that comes too slowly is given up in its middle; what comes in
    /// its place starts with pictures that were there already.
    #[test]
    fn a_network_that_slows_down_costs_no_picture() {
        for folder in ["two", "mp4"] {
            let Some(server) = pieces(folder) else { return };
            // The better one is said to fit any network, and needs six times
            // what this one gives.
            let list = String::from_utf8(server.get("/master.m3u8").unwrap()).unwrap();
            let list = list.lines().map(|l| match l.contains("1280x720") {
                true => "#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1280x720,AUDIO=\"group_s\"",
                false => l,
            });
            server.put("/master.m3u8", list.collect::<Vec<_>>().join("\n"));
            server.set_rate(50_000);
            let media = Media::open(server.url("/master.m3u8").to_string().as_ref()).unwrap();
            let p = Pipeline::play(media, Mode::Cpu, 0, |_| None, || {}).unwrap();
            let mut shown: Vec<(Micros, u32)> = Vec::new();
            loop {
                match next(&p) {
                    Output::Frame { frame, .. } => {
                        if frame.width == 640 {
                            server.set_rate(0);
                        }
                        shown.push((frame.pts, frame.width));
                    }
                    Output::End { .. } => break,
                    Output::Error(e) => panic!("{folder}: {e}"),
                    _ => {}
                }
            }
            assert_eq!(shown.len(), 300, "{folder}");
            assert!(shown.windows(2).all(|w| (w[1].0 - w[0].0 - 33_333).abs() < 1000), "{folder}: {shown:?}");
            let better = shown.iter().filter(|s| s.1 == 1280).count();
            assert!((1..60).contains(&better) && shown[better].1 == 640, "{folder}: {better}");
        }
    }

    /// A broadcast that is gone is no end either.
    #[test]
    fn a_lost_broadcast_is_told() {
        let Some(server) = pieces("ts") else { return };
        let list: String = (0..5).map(|i| format!("#EXTINF:2,\n{i}.ts\n")).collect();
        server.put("/live.m3u8", format!("#EXTM3U\n#EXT-X-TARGETDURATION:0.2\n{list}"));
        let media = Media::open(server.url("/live.m3u8").to_string().as_ref()).unwrap();
        let net = media.net.clone().unwrap();
        assert!(net.is_live());
        let p = Pipeline::play(media, Mode::Cpu, 0, |_| None, || {}).unwrap();
        assert!(picture(&p, 0) < 100_000);
        // Who asks for the list again and again has all the pieces.
        while server.requests() < 8 {
            std::thread::sleep(Duration::from_millis(5));
        }
        server.set_gone(true);
        let mut last = 0;
        loop {
            match next(&p) {
                Output::Frame { frame, .. } => last = frame.pts,
                Output::Lost { .. } => break,
                Output::End { .. } | Output::Error(_) => panic!("not the end"),
                _ => {}
            }
        }
        // All that had come was shown before that.
        assert!(last > 5_800_000, "{last}");
        // Nobody is to wait for more.
        assert!(net.state().full);
    }

    /// Films in pieces change their quality while they play.
    #[test]
    fn the_quality_can_change() {
        // In transport streams the decoder is told by the pictures alone, in
        // MP4 by what is in front of the pieces.
        for (folder, end, first) in [("two", "ts", ""), ("mp4", "m4s", "init")] {
            let Some(server) = pieces(folder) else { return };
            let mut list = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n".to_string();
            for i in 0..5 {
                let (name, map) = if i % 2 == 0 { ("low", 1) } else { ("high", 0) };
                if !first.is_empty() {
                    list += &format!("#EXT-X-MAP:URI=\"{first}_{map}.mp4\"\n");
                }
                list += &format!("#EXTINF:2,\n{name}_{i}.{end}\n");
            }
            server.put("/mixed.m3u8", list + "#EXT-X-ENDLIST\n");
            for mode in [Mode::Cpu, Mode::Gpu] {
                let media = Media::open(server.url("/mixed.m3u8").to_string().as_ref()).unwrap();
                let Ok(p) = Pipeline::play(media, mode, 0, |_| None, || {}) else {
                    eprintln!("skip: no decoder for {mode:?}");
                    continue;
                };
                let mut shown = Vec::new();
                loop {
                    match next(&p) {
                        Output::Frame { frame, .. } => shown.push((frame.pts, frame.width, frame.height)),
                        Output::End { .. } => break,
                        Output::Error(e) => panic!("{folder} {mode:?}: {e}"),
                        _ => {}
                    }
                }
                assert_eq!(shown.len(), 300, "{folder} {mode:?}");
                for (i, &(pts, w, h)) in shown.iter().enumerate() {
                    let wanted = if i / 60 % 2 == 0 { (640, 360) } else { (1280, 720) };
                    assert_eq!((w, h), wanted, "{folder} {mode:?}: picture {i}");
                    assert!((pts - i as i64 * 1_000_000 / 30).abs() < 100_000, "{folder} {mode:?}: {i} at {pts}");
                }
                // From one of them right into the other.
                for (n, to, wanted) in [(1, 2_500_000, 1280), (2, 6_500_000, 1280), (3, 4_500_000, 640)] {
                    p.seek(to);
                    let frame = loop {
                        match next(&p) {
                            Output::Frame { generation, frame } if generation == n => break frame,
                            Output::Error(e) => panic!("{folder} {mode:?}: {e}"),
                            _ => {}
                        }
                    };
                    assert_eq!(frame.width, wanted, "{folder} {mode:?}: at {to}");
                }
            }
        }
    }
}

/// What happens when the computer is too slow, and when the sound has holes.
#[cfg(test)]
mod timing_tests {
    use super::*;
    use velo_audio::ManualDevice;

    const CLIP: &str = "/var/tmp/velo-fixtures/h264_high.mp4";

    /// The CPU decoder on a computer that needs so long for every picture.
    struct Slow(Box<dyn VideoDecoder>, Duration);

    impl VideoDecoder for Slow {
        fn name(&self) -> &'static str {
            "slow"
        }
        fn send(&mut self, p: &Packet) -> velo_core::Result<()> {
            std::thread::sleep(self.1);
            self.0.send(p)
        }
        fn receive(&mut self) -> Option<VideoFrame> {
            self.0.receive()
        }
        fn drain(&mut self) {
            self.0.drain()
        }
        fn reset(&mut self) {
            self.0.reset()
        }
        fn disposable(&self, p: &Packet) -> bool {
            self.0.disposable(p)
        }
    }

    /// Plays 4.5 s with that decoder and a device that takes 50 ms of sound
    /// every 50 ms. Gives the pictures shown, how late the latest of them was
    /// in milliseconds, and how often sound was missing.
    fn play(open: OpenDecoder) -> Option<(u32, Micros, u32)> {
        if !std::path::Path::new(CLIP).exists() {
            eprintln!("skip: fixture missing");
            return None;
        }
        let mut device = None;
        let audio = |a: &StreamInfo| Some(device.insert(ManualDevice::new(a.sample_rate)).sink());
        let p = Pipeline::play_with(Media::open(Path::new(CLIP)).unwrap(), Mode::Auto, 0, open, audio, || {}).unwrap();
        let chunk = p.info.audio.as_ref().unwrap().sample_rate as usize / 20;
        let device = device.unwrap();

        let first = p.frames.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(first, Output::Frame { .. }));
        let start = Instant::now();
        p.playhead.run(0, start, 1.0);
        let (mut shown, mut worst, mut gaps) = (1, 0, 0);
        for i in 1..=90u32 {
            std::thread::sleep((start + i * Duration::from_millis(50)).saturating_duration_since(Instant::now()));
            let (_, heard) = device.pull(chunk);
            // The first ones only find what was there with the first picture.
            gaps += (i > 2 && heard < chunk * 4 / 5) as u32;
            let now = start.elapsed().as_micros() as Micros;
            while let Ok(o) = p.frames.try_recv() {
                if let Output::Frame { frame, .. } = o {
                    shown += 1;
                    worst = worst.max((now - frame.pts) / 1000);
                }
            }
        }
        Some((shown, worst, gaps))
    }

    /// Whether playing with that decoder ever goes as it should. Other tests
    /// keep the processors busy meanwhile, so it may take a few attempts.
    fn plays(open: OpenDecoder, fits: fn(u32, Micros, u32) -> bool) {
        let mut seen = Vec::new();
        for _ in 0..5 {
            let Some((shown, worst, gaps)) = play(open) else { return };
            if fits(shown, worst, gaps) {
                return;
            }
            seen.push(format!("{shown} pictures, up to {worst} ms late, {gaps} gaps in the sound"));
        }
        panic!("{seen:#?}");
    }

    /// Pictures come at 30 per second, more than can be decoded: those nothing
    /// refers to are left out.
    #[test]
    fn a_slow_computer_leaves_out_pictures_not_sound() {
        let open: OpenDecoder = |s, _| Ok(Box::new(Slow(velo_video::open(s, Mode::Cpu)?, Duration::from_millis(40))));
        plays(open, |shown, worst, gaps| gaps == 0 && worst < 700 && shown > 60);
    }

    /// Not even the others are decoded in time: on from keyframe to keyframe.
    #[test]
    fn a_very_slow_computer_keeps_up_too() {
        let open: OpenDecoder = |s, _| Ok(Box::new(Slow(velo_video::open(s, Mode::Cpu)?, Duration::from_millis(120))));
        plays(open, |shown, worst, gaps| gaps == 0 && worst < 1_800 && shown > 10);
    }

    /// Films often have keyframes that pictures around them reach across. After
    /// a seek to one, those before it are not there; the decoder has to go on,
    /// not to hand over to the one on the CPU.
    #[test]
    fn a_seek_leaves_out_no_pictures() {
        for film in ["open_gop.mp4", "open_gop_hevc.mp4"] {
            // Not every computer has a decoder for HEVC.
            match Pipeline::start(format!("/var/tmp/velo-fixtures/{film}").into(), Mode::Auto, 0, |_| None, || {}) {
                Ok(p) => seek_around(&p),
                Err(e) => eprintln!("skip {film}: {e}"),
            }
        }
    }

    fn seek_around(p: &Pipeline) {
        for (generation, to) in [(1, 4_100_000), (2, 1_500_000), (3, 7_000_000)] {
            p.seek(to);
            let mut last = None;
            loop {
                match p.frames.recv_timeout(Duration::from_secs(5)).unwrap() {
                    Output::Frame { generation: g, frame } if g == generation && frame.pts >= to => {
                        let step = frame.pts - last.unwrap_or(to);
                        assert!(step <= 34_000, "after a seek to {to}: nothing for {step} before {}", frame.pts);
                        last = Some(frame.pts);
                    }
                    Output::End { generation: g } if g == generation => break,
                    Output::Error(e) => panic!("{e}"),
                    Output::Decoder(d) => panic!("{d} had to take over after a seek to {to}"),
                    _ => {}
                }
            }
            assert!(last > Some(9_900_000));
        }
    }

    /// As when headphones are pulled out: the picture goes on, and the sound
    /// with it once there is another device.
    #[test]
    fn goes_on_when_the_sound_device_is_lost() {
        if !std::path::Path::new(CLIP).exists() {
            return eprintln!("skip: fixture missing");
        }
        let mut device = None;
        let audio = |a: &StreamInfo| Some(device.insert(ManualDevice::new(a.sample_rate)).sink());
        let mut p = Pipeline::start(CLIP.into(), Mode::Cpu, 0, audio, || {}).unwrap();
        // Nobody takes sound from it, so pictures stop coming after a while.
        while p.frames.recv_timeout(Duration::from_millis(300)).is_ok() {}
        p.set_sink(None);
        assert!(p.frames.recv_timeout(Duration::from_secs(5)).is_ok(), "stuck without a device");
        assert!(p.set_audio(p.info.audio_tracks[0].index).is_err());

        let new = ManualDevice::new(44_100);
        p.set_sink(Some(new.sink()));
        p.set_audio(p.info.audio_tracks[0].index).unwrap();
        p.seek(2_000_000);
        let limit = Instant::now() + Duration::from_secs(5);
        let heard = loop {
            assert!(Instant::now() < limit, "no sound on the new device");
            let _ = p.frames.recv_timeout(Duration::from_millis(20));
            if let (Some(at), 1..) = new.pull(441) {
                break at;
            }
        };
        assert!((2_000_000..2_200_000).contains(&heard), "sound from {heard}");
    }

    #[test]
    fn starts_where_it_is_told_to() {
        if !std::path::Path::new(CLIP).exists() {
            return eprintln!("skip: fixture missing");
        }
        let mut device = None;
        let audio = |a: &StreamInfo| Some(device.insert(ManualDevice::new(a.sample_rate)).sink());
        let p = Pipeline::start(CLIP.into(), Mode::Cpu, 2_500_000, audio, || {}).unwrap();
        assert_eq!(p.from, 2_500_000);
        let Ok(Output::Frame { generation: 0, frame }) = p.frames.recv_timeout(Duration::from_secs(5)) else {
            panic!("no picture")
        };
        assert_eq!(frame.pts, 2_000_000, "from the keyframe before it");
        let device = device.unwrap();
        while p.frames.recv_timeout(Duration::from_millis(300)).is_ok() {}
        assert_eq!(device.pull(100).0, Some(2_500_000), "sound from the place itself");

        // Past the end, as when the file has become shorter.
        let p = Pipeline::start(CLIP.into(), Mode::Cpu, 99_000_000, |_| None, || {}).unwrap();
        assert!(p.from < 5_100_000);
        assert!(p.frames.recv_timeout(Duration::from_secs(5)).is_ok());
    }
}

#[cfg(test)]
mod trim_tests {
    use super::trim_before;

    #[test]
    fn cuts_samples_before_the_seek_target() {
        // 10 stereo frames at 1000 Hz: one frame per ms. Packet at 0, target
        // 3 ms: 3 frames of two samples go.
        assert_eq!(trim_before(20, 0, 2, 1000, 3000), (6, 3000));
        assert_eq!(trim_before(20, 5000, 2, 1000, 3000), (0, 5000));
        assert_eq!(trim_before(20, 0, 2, 1000, 1_000_000), (20, 1_000_000));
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
        let p = Pipeline::start(path, velo_video::Mode::Auto, 0, |_| None, || {})?;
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
        let Ok(p) = Pipeline::start(path, mode, 0, |_| None, || {}) else { return Ok(()) };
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
