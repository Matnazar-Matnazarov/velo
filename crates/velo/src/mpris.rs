//! MPRIS (org.mpris.MediaPlayer2) on the session bus, so the desktop's media
//! widgets and keys (DMS bar, playerctl, XF86Audio*) see and control velo.
//!
//! D-Bus calls arrive on zbus's own thread and are forwarded to the UI as
//! [`Cmd`]s; the UI publishes its state with [`Mpris::update`]. Nothing here
//! runs per frame: updates are sent only when something visible changed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use velo_core::Micros;

use crate::playlist::Repeat;
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, OwnedVariant as OwnedValue, Variant as Value};
use zbus::{connection, interface};

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const TRACK: &str = "/org/velo/track/0";

#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    PlayPause,
    Play,
    Pause,
    Stop,
    /// Relative seek, microseconds.
    Seek(Micros),
    /// Absolute position, microseconds.
    SetPosition(Micros),
    Volume(f64),
    Rate(f64),
    Raise,
    Quit,
    Next,
    Previous,
    Repeat(Repeat),
    Shuffle(bool),
    Open(std::path::PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub playing: bool,
    pub stopped: bool,
    pub position: Micros,
    pub length: Micros,
    pub volume: f64,
    pub rate: f64,
    pub title: String,
    pub url: String,
    pub repeat: Repeat,
    pub shuffle: bool,
}

impl Default for State {
    fn default() -> Self {
        Self { playing: false, stopped: true, position: 0, length: 0, volume: 1.0, rate: 1.0, title: String::new(), url: String::new(), repeat: Repeat::Next, shuffle: false }
    }
}

impl State {
    fn status(&self) -> &'static str {
        if self.stopped {
            "Stopped"
        } else if self.playing {
            "Playing"
        } else {
            "Paused"
        }
    }

    /// MPRIS has no word for "one video, then stop": it shows as no loop.
    fn loop_status(&self) -> &'static str {
        match self.repeat {
            Repeat::Next | Repeat::Stop => "None",
            Repeat::One => "Track",
            Repeat::All => "Playlist",
        }
    }

    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        let mut put = |k: &str, v: Value<'_>| {
            if let Ok(v) = OwnedValue::try_from(v) {
                m.insert(k.to_string(), v);
            }
        };
        put("mpris:trackid", Value::from(ObjectPath::from_static_str_unchecked(TRACK)));
        if self.length > 0 {
            put("mpris:length", Value::from(self.length));
        }
        put("xesam:title", Value::from(self.title.as_str()));
        if !self.url.is_empty() {
            put("xesam:url", Value::from(self.url.as_str()));
        }
        m
    }
}

type Send = Arc<dyn Fn(Cmd) + std::marker::Send + Sync>;

struct Root {
    send: Send,
}

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        (self.send)(Cmd::Raise)
    }
    fn quit(&self) {
        (self.send)(Cmd::Quit)
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> &str {
        "velo"
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        "velo"
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        vec!["file".into()]
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        ["video/mp4", "video/x-matroska", "video/webm"].map(String::from).to_vec()
    }
}

struct Player {
    send: Send,
    state: Arc<Mutex<State>>,
}

impl Player {
    fn get(&self) -> State {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn play_pause(&self) {
        (self.send)(Cmd::PlayPause)
    }
    fn play(&self) {
        (self.send)(Cmd::Play)
    }
    fn pause(&self) {
        (self.send)(Cmd::Pause)
    }
    fn stop(&self) {
        (self.send)(Cmd::Stop)
    }
    fn next(&self) {
        (self.send)(Cmd::Next)
    }
    fn previous(&self) {
        (self.send)(Cmd::Previous)
    }
    fn seek(&self, offset: i64) {
        (self.send)(Cmd::Seek(offset))
    }
    fn set_position(&self, track: ObjectPath<'_>, position: i64) {
        if track.as_str() == TRACK {
            (self.send)(Cmd::SetPosition(position))
        }
    }
    fn open_uri(&self, uri: &str) {
        if let Some(p) = crate::portal::file_path(uri) {
            (self.send)(Cmd::Open(p))
        }
    }

    #[zbus(property)]
    fn loop_status(&self) -> &str {
        self.get().loop_status()
    }
    #[zbus(property)]
    fn set_loop_status(&mut self, s: &str) {
        (self.send)(Cmd::Repeat(match s {
            "Track" => Repeat::One,
            "Playlist" => Repeat::All,
            _ => Repeat::Next,
        }))
    }
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.get().shuffle
    }
    #[zbus(property)]
    fn set_shuffle(&mut self, on: bool) {
        (self.send)(Cmd::Shuffle(on))
    }

    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.get().status().into()
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        self.get().metadata()
    }
    #[zbus(property)]
    fn position(&self) -> i64 {
        self.get().position
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.get().volume
    }
    #[zbus(property)]
    fn set_volume(&mut self, v: f64) {
        (self.send)(Cmd::Volume(v))
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.get().rate
    }
    #[zbus(property)]
    fn set_rate(&mut self, r: f64) {
        (self.send)(Cmd::Rate(r))
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.25
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        3.0
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

pub struct Mpris {
    conn: zbus::Connection,
    state: Arc<Mutex<State>>,
    sent: State,
}

impl Mpris {
    /// Registers on the session bus; `None` (logged) when there is none.
    pub fn start(send: impl Fn(Cmd) + std::marker::Send + Sync + 'static, initial: State) -> Option<Self> {
        let send: Send = Arc::new(send);
        let state = Arc::new(Mutex::new(initial.clone()));
        let name = format!("org.mpris.MediaPlayer2.velo.instance{}", std::process::id());
        let built = pollster::block_on(async {
            connection::Builder::session()
                .name(name)
                .serve_at(PATH, Root { send: send.clone() })
                .serve_at(PATH, Player { send, state: state.clone() })
                .build()
                .await
        });
        match built {
            Ok(conn) => Some(Self { conn, state, sent: initial }),
            Err(e) => {
                log::warn!("MPRIS unavailable: {e}");
                None
            }
        }
    }

    /// Publishes `s`; signals only the properties that changed. Position is
    /// not signalled (clients poll it), except through `seeked`.
    pub fn update(&mut self, s: State) {
        if let Ok(mut cur) = self.state.lock() {
            *cur = s.clone();
        }
        let mut changed: HashMap<&str, Value<'_>> = HashMap::new();
        if s.status() != self.sent.status() {
            changed.insert("PlaybackStatus", Value::from(s.status()));
        }
        if (s.volume - self.sent.volume).abs() > 1e-6 {
            changed.insert("Volume", Value::from(s.volume));
        }
        if (s.rate - self.sent.rate).abs() > 1e-6 {
            changed.insert("Rate", Value::from(s.rate));
        }
        if s.loop_status() != self.sent.loop_status() {
            changed.insert("LoopStatus", Value::from(s.loop_status()));
        }
        if s.shuffle != self.sent.shuffle {
            changed.insert("Shuffle", Value::from(s.shuffle));
        }
        if s.title != self.sent.title || s.length != self.sent.length || s.url != self.sent.url {
            changed.insert("Metadata", Value::from(s.metadata()));
        }
        if !changed.is_empty() {
            let invalidated: Vec<&str> = Vec::new();
            self.emit("org.freedesktop.DBus.Properties", "PropertiesChanged", &(PLAYER, changed, invalidated));
        }
        self.sent = s;
    }

    /// Tells clients the position jumped (they extrapolate it otherwise).
    pub fn seeked(&self, position: Micros) {
        if let Ok(mut cur) = self.state.lock() {
            cur.position = position;
        }
        self.emit(PLAYER, "Seeked", &(position,));
    }

    fn emit<B>(&self, iface: &str, name: &str, body: &B)
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
    {
        let sent = match SignalEmitter::new(&self.conn, PATH) {
            Ok(e) => pollster::block_on(e.emit(iface, name, body)),
            Err(e) => Err(e),
        };
        if let Err(e) = sent {
            log::debug!("MPRIS signal {name}: {e}");
        }
    }
}
