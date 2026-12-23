//! Keeps the screen on while a video plays, through the desktop's
//! `org.freedesktop.ScreenSaver` service (niri, KDE, GNOME and others).

use std::sync::mpsc::{self, Sender};

/// Talks to the service on its own thread: a slow D-Bus reply must never
/// hold up a picture. Dropping it (or the process ending) lets the screen
/// sleep again.
pub struct Inhibitor {
    tx: Sender<bool>,
    on: bool,
}

const NAME: &str = "org.freedesktop.ScreenSaver";
const PATH: &str = "/org/freedesktop/ScreenSaver";

fn call<B, R>(conn: &zbus::Connection, method: &str, body: &B) -> zbus::Result<R>
where
    B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    pollster::block_on(conn.call_method(Some(NAME), PATH, Some(NAME), method, body))?.body().deserialize()
}

impl Inhibitor {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new().name("velo-inhibit".into()).spawn(move || {
            let mut conn = None;
            let mut cookie: Option<u32> = None;
            while let Ok(mut want) = rx.recv() {
                // Only the latest wish counts.
                while let Ok(w) = rx.try_recv() {
                    want = w;
                }
                if want == cookie.is_some() {
                    continue;
                }
                if conn.is_none() {
                    conn = pollster::block_on(zbus::Connection::session()).ok();
                }
                let Some(c) = &conn else { continue };
                if want {
                    match call(c, "Inhibit", &("Velo", "Video ijrosi")) {
                        Ok(id) => cookie = Some(id),
                        Err(e) => log::debug!("screen inhibit: {e}"),
                    }
                } else if let Some(id) = cookie.take()
                    && let Err(e) = call::<_, ()>(c, "UnInhibit", &(id,))
                {
                    log::debug!("screen inhibit: {e}");
                }
            }
        });
        if let Err(e) = spawned {
            log::warn!("screen inhibit: {e}");
        }
        Self { tx, on: false }
    }

    pub fn set(&mut self, on: bool) {
        if on != self.on {
            self.on = on;
            let _ = self.tx.send(on);
        }
    }
}
