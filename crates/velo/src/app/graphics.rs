use super::*;

/// How often and how long to try for another device: a driver that starts again
/// or is being updated takes a few seconds.
const TRIES: u32 = 60;
const EVERY: Duration = Duration::from_millis(500);

impl Player {
    pub(super) fn start_graphics(&mut self, event_loop: &ActiveEventLoop, window: &Arc<Window>) -> Result<(), String> {
        let size = window.inner_size();
        let r = Renderer::new(event_loop.owned_display_handle(), window.clone(), size.width, size.height)
            .map_err(|e| e.to_string())?;
        let direct = r.supports_dmabuf() && std::env::var_os("VELO_NO_ZERO_COPY").is_none();
        velo_core::ZERO_COPY.store(direct, Ordering::Relaxed);
        self.renderer = Some(r);
        Ok(())
    }

    /// The graphics device is gone: goes on with a new one as soon as there is
    /// one, at the same place.
    pub(super) fn renew_graphics(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.clone() else { return };
        // The window takes a new one only when it is rid of the old.
        self.renderer = None;
        if let Err(e) = self.start_graphics(event_loop, &window) {
            self.graphics_tries += 1;
            if self.graphics_tries >= TRIES {
                eprintln!("velo: GPU: {e}");
                return event_loop.exit();
            }
            let proxy = self.proxy.clone();
            let _ = std::thread::Builder::new().name("velo-graphics".into()).stack_size(64 << 10).spawn(move || {
                std::thread::sleep(EVERY);
                let _ = proxy.send_event(Wake::Graphics);
            });
            return;
        }
        log::info!("going on with a new graphics device");
        self.graphics_tries = 0;
        // Letters and covers were in its memory, and so was the picture.
        self.painter = Painter::new();
        self.shelf.forget_pictures();
        self.preview = None;
        if self.pipeline.is_some() {
            if self.ended {
                // Its last picture, not what comes after it.
                self.clock.pause();
            }
            self.seek_to(self.shown_pts);
        }
        window.request_redraw();
    }
}
