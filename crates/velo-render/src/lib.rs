//! GPU presentation: uploads planar YUV, converts to RGB in a shader and
//! letterboxes it into the window.
//!
//! Colour conversion happens on the GPU, so the CPU only copies the planes
//! once into textures. Nothing is drawn unless asked: the caller redraws on a
//! new frame or a resize, never on a timer.

mod drivers;
mod fields;
mod icons;
mod picture;
pub mod ui;
mod view;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use picture::Picture;
use velo_core::VideoFrame;

pub use drivers::loader_setting;
pub use view::{Aspect, Tone, Turn, View};

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("no suitable GPU adapter: {0}")]
    Adapter(String),
    #[error("device: {0}")]
    Device(String),
    #[error("surface: {0}")]
    Surface(String),
}

/// Window formats in order of preference. Ten bits per channel show 10-bit
/// video without banding and are as small as eight; the 16-bit float format
/// some drivers list first takes twice the memory and bandwidth.
fn pick_format(offered: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as T;
    [T::Rgb10a2Unorm, T::Bgra8Unorm, T::Rgba8Unorm]
        .into_iter()
        .find(|f| offered.contains(f))
        .or_else(|| offered.iter().copied().find(|f| !f.has_srgb_suffix()))
        .or_else(|| offered.first().copied())
}

/// How to turn a four-byte pixel of the window's format into 8-bit RGB.
fn to_rgb8(format: wgpu::TextureFormat) -> Option<fn([u8; 4]) -> [u8; 3]> {
    use wgpu::TextureFormat as T;
    Some(match format.remove_srgb_suffix() {
        T::Bgra8Unorm => |p| [p[2], p[1], p[0]],
        T::Rgba8Unorm => |p| [p[0], p[1], p[2]],
        T::Rgb10a2Unorm => |p| {
            let v = u32::from_le_bytes(p);
            [v, v >> 10, v >> 20].map(|c| (((c & 0x3ff) * 255 + 511) / 1023) as u8)
        },
        _ => return None,
    })
}

/// A picture read back from the GPU, tightly packed 8-bit RGB.
pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

type MakeSurface = Box<dyn Fn() -> Result<wgpu::Surface<'static>, wgpu::CreateSurfaceError>>;

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    /// Makes the surface again when the system has taken it away.
    make_surface: MakeSurface,
    /// Draws in a row that came to nothing.
    failures: u32,
    device: wgpu::Device,
    /// The driver has given up on the device: after a crash of its own, an
    /// update, or when the card was taken out.
    lost: Arc<AtomicBool>,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    picture: Picture,
    /// How the picture is placed and coloured.
    pub view: View,
    adapter_name: String,
    has_r16: bool,
    ui: ui::UiPipeline,
}

impl Renderer {
    /// `display` is the windowing system's display connection (needed by
    /// the GL backend on Wayland); `target` is the window.
    pub fn new<D, T>(display: D, target: T, width: u32, height: u32) -> Result<Self, RenderError>
    where
        D: wgpu::wgt::WgpuHasDisplayHandle + Clone,
        T: Into<wgpu::SurfaceTarget<'static>> + Clone + 'static,
    {
        // Vulkan first, GL only as a fallback: bringing up both at once loads
        // every GL driver on the system (Mesa's LLVM, vendor EGL) for nothing,
        // which costs ~150 MB of memory. WGPU_BACKEND still overrides this.
        let user_choice = std::env::var_os("WGPU_BACKEND").is_some();
        let order: &[wgpu::Backends] = if user_choice {
            &[wgpu::Backends::all()]
        } else if cfg!(windows) {
            // Direct3D is the one every Windows driver is tested with.
            &[wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL]
        } else {
            &[wgpu::Backends::VULKAN, wgpu::Backends::GL]
        };
        let mut last_err = String::from("no backend");
        let mut found = None;
        for &backends in order {
            let mut desc = wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(display.clone()));
            if !user_choice {
                desc.backends = backends;
            }
            let instance = wgpu::Instance::new(desc);
            let surface = match instance.create_surface(target.clone()) {
                Ok(s) => s,
                Err(e) => {
                    last_err = e.to_string();
                    continue;
                }
            };
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })) {
                Ok(a) => {
                    let target = target.clone();
                    let again: MakeSurface = Box::new(move || instance.create_surface(target.clone()));
                    found = Some((surface, a, again));
                    break;
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        let (surface, adapter, make_surface) = found.ok_or(RenderError::Adapter(last_err))?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?})", info.name, info.backend);
        let has_r16 = adapter.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("velo"),
            required_features: if has_r16 { wgpu::Features::TEXTURE_FORMAT_16BIT_NORM } else { wgpu::Features::empty() },
            // The default sets aside 200 MB for games that make thousands of
            // textures; here there are a handful.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            required_limits: wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
            ..Default::default()
        }))
        .map_err(|e| RenderError::Device(e.to_string()))?;
        let lost = Arc::new(AtomicBool::new(false));
        let mark = lost.clone();
        device.set_device_lost_callback(move |reason, why| {
            // Also called when the device is let go of at the end.
            if matches!(reason, wgpu::DeviceLostReason::Unknown) {
                log::warn!("the graphics device is lost: {why}");
                mark.store(true, Ordering::Relaxed);
            }
        });
        // An error would end the program otherwise. One picture is not worth
        // that, and nothing works any more on a device that is lost.
        device.on_uncaptured_error(Arc::new(|e: wgpu::Error| log::error!("graphics: {e}")));

        let caps = surface.get_capabilities(&adapter);
        // Video samples are already gamma-encoded: an sRGB surface would encode them twice.
        log::debug!("surface formats: {:?}", caps.formats);
        let format = pick_format(&caps.formats).ok_or_else(|| RenderError::Surface("no formats".into()))?;
        let mut config = surface
            .get_default_config(&adapter, width.max(1), height.max(1))
            .ok_or_else(|| RenderError::Surface("surface not supported by adapter".into()))?;
        config.format = format;
        // Mailbox never blocks: with FIFO, Mesa's Wayland driver waits for a
        // frame callback that a hidden window never gets, freezing the caller.
        // On Wayland the compositor still shows whole frames only, so no tearing.
        config.present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::AutoVsync
        };
        config.desired_maximum_frame_latency = 2;
        surface.configure(&device, &config);

        let ui = ui::UiPipeline::new(&device, config.format);
        let picture = Picture::new(&device, &queue, config.format);
        Ok(Self {
            ui,
            picture,
            surface,
            make_surface,
            failures: 0,
            device,
            lost,
            queue,
            config,
            view: View::default(),
            adapter_name,
            has_r16,
        })
    }

    /// Whether nothing will be drawn any more: another renderer has to take
    /// over, once this one is dropped.
    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Whether 10-bit frames can be shown at full precision.
    pub fn supports_10bit(&self) -> bool {
        self.has_r16
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    /// Whether frames can be shown straight from GPU memory (DMA-BUF).
    pub fn supports_dmabuf(&self) -> bool {
        self.picture.supports_dmabuf()
    }

    /// The picture for the next [`Renderer::draw`].
    pub fn show(&mut self, f: VideoFrame) {
        self.picture.show(f);
    }

    /// Where the picture is in the window, in pixels: left, top, right and
    /// bottom. All of the window without one.
    pub fn picture_at(&self, view: &View) -> [f32; 4] {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let size = self.picture.size();
        if size == (0, 0) {
            return [0.0, 0.0, w, h];
        }
        let p = view.place(size, (self.config.width, self.config.height));
        let (x, y) = ((1.0 + p.shift.0) * w / 2.0, (1.0 - p.shift.1) * h / 2.0);
        let (dx, dy) = (p.scale.0 * w / 2.0, p.scale.1 * h / 2.0);
        [x - dx, y - dy, x + dx, y + dy]
    }

    /// Moves a zoomed-in picture by a fraction of the window's half-size.
    pub fn pan(&self, view: &mut View, d: (f32, f32)) {
        view.pan_by(d, self.picture.size(), (self.config.width, self.config.height));
    }

    /// Forgets the picture (the video was closed), which frees its memory.
    pub fn forget_video(&mut self) {
        self.picture.forget();
    }

    /// Reads the current picture back at its full size, without controls,
    /// zoom or black bars. `None` when there is no picture or the GPU fails.
    pub fn capture(&mut self) -> Option<Shot> {
        let size = self.picture.size();
        if size == (0, 0) {
            return None;
        }
        let max = self.device.limits().max_texture_dimension_2d;
        let whole = View { zoom: 1.0, pan: (0.0, 0.0), aspect: Aspect::Fit, ..self.view };
        let (width, height) = whole.shown_size(size);
        let (width, height) = ((width.round() as u32).clamp(1, max), (height.round() as u32).clamp(1, max));
        if !self.picture.prepare(View { aspect: Aspect::Stretch, ..whole }, (width, height)) {
            return None;
        }
        let target = make_target(&self.device, self.config.format, (width, height));
        read_back(&self.device, &self.queue, &target, |pass| self.picture.draw(pass))
    }

    /// Draws the current frame (or black) with `overlay` on top. `pre_present`
    /// runs just before the frame is handed to the compositor (winit uses it
    /// to throttle redraws). Returns false if the surface was not ready; the
    /// caller should redraw later.
    pub fn draw(&mut self, overlay: &mut ui::Painter, pre_present: impl FnOnce()) -> bool {
        use wgpu::CurrentSurfaceTexture as T;
        if self.is_lost() {
            return false;
        }
        let frame = match self.surface.get_current_texture() {
            T::Success(t) | T::Suboptimal(t) => t,
            // Nobody sees it; the system asks for a picture when that changes.
            T::Occluded => return true,
            other => {
                self.failures += 1;
                // Only now does it get to say that the device is lost.
                let _ = self.device.poll(wgpu::PollType::Poll);
                if self.is_lost() {
                    return false;
                }
                if self.failures > 3 {
                    // Not a passing thing: do not use up the CPU with trying.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if matches!(other, T::Lost) {
                    match (self.make_surface)() {
                        Ok(new) => self.surface = new,
                        Err(e) => log::warn!("surface: {e}"),
                    }
                }
                if !matches!(other, T::Timeout) {
                    self.surface.configure(&self.device, &self.config);
                }
                return false;
            }
        };
        self.failures = 0;
        self.picture.prepare(self.view, (self.config.width, self.config.height));
        let view = frame.texture.create_view(&Default::default());
        self.ui.prepare(&self.device, &self.queue, overlay, (self.config.width, self.config.height));
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("video"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            self.picture.draw(&mut pass);
            self.ui.draw(&mut pass, overlay);
        }
        self.queue.submit([enc.finish()]);
        pre_present();
        self.queue.present(frame);
        true
    }
}

/// Draws `overlay` alone, on black, without a window: for looking at the
/// interface in tests. `None` without a GPU.
pub fn draw_offscreen(overlay: &mut ui::Painter, (width, height): (u32, u32)) -> Option<Shot> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).ok()?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).ok()?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut ui = ui::UiPipeline::new(&device, format);
    ui.prepare(&device, &queue, overlay, (width, height));
    let target = make_target(&device, format, (width, height));
    read_back(&device, &queue, &target, |pass| ui.draw(pass, overlay))
}

fn make_target(device: &wgpu::Device, format: wgpu::TextureFormat, (width, height): (u32, u32)) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("capture"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

/// Runs `draw` on `target` and copies the result to memory.
fn read_back(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    target: &wgpu::Texture,
    draw: impl FnOnce(&mut wgpu::RenderPass<'_>),
) -> Option<Shot> {
    let size = target.size();
    let (width, height) = (size.width, size.height);
    let Some(to_rgb) = to_rgb8(target.format()) else {
        log::warn!("capture: {:?} is not supported", target.format());
        return None;
    };
    let row = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("capture"),
        size: row as u64 * height as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let view = target.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    draw(&mut enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("capture"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    }));
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(height) },
        },
        size,
    );
    queue.submit([enc.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |r| drop(tx.send(r)));
    if let Err(e) = device.poll(wgpu::PollType::wait_indefinitely()) {
        log::warn!("capture: {e}");
        return None;
    }
    rx.recv().ok()?.ok()?;
    let data = buffer.get_mapped_range(..).ok()?;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for line in data.chunks_exact(row as usize) {
        for p in line[..width as usize * 4].as_chunks::<4>().0 {
            rgb.extend_from_slice(&to_rgb([p[0], p[1], p[2], p[3]]));
        }
    }
    Some(Shot { width, height, rgb })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_formats_are_preferred() {
        use wgpu::TextureFormat as T;
        assert_eq!(pick_format(&[T::Rgba16Float, T::Bgra8UnormSrgb, T::Bgra8Unorm, T::Rgb10a2Unorm]), Some(T::Rgb10a2Unorm));
        assert_eq!(pick_format(&[T::Bgra8UnormSrgb, T::Bgra8Unorm]), Some(T::Bgra8Unorm));
        assert_eq!(pick_format(&[T::Rgba16Float]), Some(T::Rgba16Float));
        assert_eq!(pick_format(&[]), None);
        let ten = to_rgb8(T::Rgb10a2Unorm).unwrap();
        assert_eq!(ten((1023u32 | 512 << 10 | 3 << 30).to_le_bytes()), [255, 128, 0]);
    }
}
