//! The media overlay of Windows (System Media Transport Controls): media keys,
//! the buttons of headphones and the card next to the volume slider.

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton as Button,
    SystemMediaTransportControlsButtonPressedEventArgs as Pressed, SystemMediaTransportControlsTimelineProperties,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::core::{HSTRING, factory};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::super::{Cmd, State};
use velo_core::Micros;

/// The card moves its own slider in between, so its place is told rarely.
const PLACE_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

pub struct MediaControls {
    controls: SystemMediaTransportControls,
    sent: Option<State>,
    placed: std::time::Instant,
}

fn span(t: Micros) -> TimeSpan {
    TimeSpan { Duration: t * 10 }
}

impl MediaControls {
    /// Ties the controls to the window; `None` (logged) when Windows refuses.
    pub fn start(
        window: &winit::window::Window,
        send: impl Fn(Cmd) + Send + Sync + 'static,
        initial: State,
    ) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
        match Self::connect(HWND(handle.hwnd.get() as *mut _), send) {
            Ok(controls) => {
                let mut s = Self { controls, sent: None, placed: std::time::Instant::now() };
                s.update(initial);
                Some(s)
            }
            Err(e) => {
                log::warn!("media controls unavailable: {e}");
                None
            }
        }
    }

    fn connect(
        window: HWND,
        send: impl Fn(Cmd) + Send + Sync + 'static,
    ) -> windows::core::Result<SystemMediaTransportControls> {
        // SAFETY: the window belongs to this thread and outlives the controls.
        let c: SystemMediaTransportControls = unsafe {
            factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?.GetForWindow(window)?
        };
        c.SetIsPlayEnabled(true)?;
        c.SetIsPauseEnabled(true)?;
        c.SetIsStopEnabled(true)?;
        c.SetIsNextEnabled(true)?;
        c.SetIsPreviousEnabled(true)?;
        c.ButtonPressed(&TypedEventHandler::new(move |_, pressed: windows::core::Ref<Pressed>| {
            let Some(pressed) = pressed.as_ref() else { return Ok(()) };
            match pressed.Button()? {
                Button::Play => send(Cmd::Play),
                Button::Pause => send(Cmd::Pause),
                Button::Stop => send(Cmd::Stop),
                Button::Next => send(Cmd::Next),
                Button::Previous => send(Cmd::Previous),
                _ => {}
            }
            Ok(())
        }))?;
        Ok(c)
    }

    /// Publishes `s`; only what changed is sent.
    pub fn update(&mut self, s: State) {
        if let Err(e) = self.publish(&s) {
            log::debug!("media controls: {e}");
        }
        self.sent = Some(s);
    }

    fn publish(&mut self, s: &State) -> windows::core::Result<()> {
        let old = self.sent.as_ref();
        if old.is_none_or(|o| (o.playing, o.stopped) != (s.playing, s.stopped)) {
            self.controls.SetPlaybackStatus(match (s.stopped, s.playing) {
                (true, _) => MediaPlaybackStatus::Stopped,
                (_, true) => MediaPlaybackStatus::Playing,
                _ => MediaPlaybackStatus::Paused,
            })?;
        }
        if old.is_none_or(|o| o.title != s.title) {
            let card = self.controls.DisplayUpdater()?;
            card.SetType(MediaPlaybackType::Video)?;
            card.VideoProperties()?.SetTitle(&HSTRING::from(&s.title))?;
            card.Update()?;
        }
        if old.is_none_or(|o| o.length != s.length || o.playing != s.playing) || self.placed.elapsed() >= PLACE_EVERY {
            self.place(s.position, s.length)?;
        }
        Ok(())
    }

    fn place(&mut self, position: Micros, length: Micros) -> windows::core::Result<()> {
        self.placed = std::time::Instant::now();
        let t = SystemMediaTransportControlsTimelineProperties::new()?;
        t.SetStartTime(span(0))?;
        t.SetEndTime(span(length))?;
        t.SetPosition(span(position.clamp(0, length.max(0))))?;
        self.controls.UpdateTimelineProperties(&t)
    }

    /// Tells the card that the position jumped.
    pub fn seeked(&mut self, position: Micros) {
        let length = self.sent.as_ref().map_or(0, |s| s.length);
        if let Err(e) = self.place(position, length) {
            log::debug!("media controls: {e}");
        }
    }
}
