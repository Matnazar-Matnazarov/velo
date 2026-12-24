//! What Velo asks of the desktop around it: media keys, the "open" dialog,
//! keeping the screen on, the clipboard and the folders of the user.
//!
//! Every system has a module with the same names in it, so the rest of the
//! player never asks which one it runs on.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::*;
#[cfg(windows)]
pub use windows::*;

use velo_core::Micros;

use crate::playlist::Repeat;

/// What the desktop's media controls ask for. Not every system has all of it.
#[cfg_attr(windows, allow(dead_code))]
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

/// What the desktop's media controls show.
#[cfg_attr(windows, allow(dead_code))]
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
        Self {
            playing: false,
            stopped: true,
            position: 0,
            length: 0,
            volume: 1.0,
            rate: 1.0,
            title: String::new(),
            url: String::new(),
            repeat: Repeat::Next,
            shuffle: false,
        }
    }
}
