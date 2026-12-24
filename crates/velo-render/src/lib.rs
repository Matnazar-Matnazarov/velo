//! GPU presentation: uploads planar YUV, converts to RGB in a shader and
//! letterboxes it into the window.
//!
//! Colour conversion happens on the GPU, so the CPU only copies the planes
//! once into textures. Nothing is drawn unless asked: the caller redraws on a
//! new frame or a resize, never on a timer.

mod drivers;
mod icons;
pub mod ui;
mod view;

use std::borrow::Cow;

use velo_core::{ColorSpace, PixelFormat, VideoFrame};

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

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforms {
    /// Rows of the YCbCr -> RGB matrix (xyz) and a constant to add (w).
    rows: [[f32; 4]; 3],
    /// Added to (Y, Cb, Cr) before the matrix.
    offset: [f32; 4],
    /// Quad scale in clip space (letterbox), semi-planar flag, unused.
    scale: [f32; 4],
    /// Quad centre in clip space; zw unused.
    shift: [f32; 4],
    /// 2x2 matrix (row by row) turning screen into texture coordinates.
    turn: [f32; 4],
}

type Matrix = ([[f32; 4]; 3], [f32; 4]);

/// YCbCr -> RGB matrix and offset for a colour space and range, for samples
/// normalised to 0..1 by the texture (`unorm_max` = largest texel value
/// divided by the largest sample value, e.g. 65535/1023 for 10-bit in 16-bit).
fn yuv_matrix(color: ColorSpace, full_range: bool, unorm_max: f32) -> Matrix {
    let (kr, kb) = match color {
        ColorSpace::Bt601 => (0.299, 0.114),
        ColorSpace::Bt709 => (0.2126, 0.0722),
        ColorSpace::Bt2020 => (0.2627, 0.0593),
    };
    let kg = 1.0 - kr - kb;
    let (ys, cs, yo) = if full_range { (1.0, 1.0, 0.0) } else { (255.0 / 219.0, 255.0 / 224.0, -16.0 / 255.0) };
    let rows = [
        [ys, 0.0, 2.0 * (1.0 - kr) * cs, 0.0],
        [ys, -2.0 * kb * (1.0 - kb) / kg * cs, -2.0 * kr * (1.0 - kr) / kg * cs, 0.0],
        [ys, 2.0 * (1.0 - kb) * cs, 0.0, 0.0],
    ];
    let offset = [yo, -128.0 / 255.0, -128.0 / 255.0, 0.0];
    // Rescale input first: (s * k + o) = k * (s + o / k).
    let k = unorm_max;
    (rows.map(|r| r.map(|c| c * k)), offset.map(|o| o / k))
}

const SHADER: &str = r#"
struct U { rows: array<vec4<f32>, 3>, offset: vec4<f32>, scale: vec4<f32>, shift: vec4<f32>, turn: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var ty: texture_2d<f32>;
@group(0) @binding(2) var tu: texture_2d<f32>;
@group(0) @binding(3) var tv: texture_2d<f32>;
@group(0) @binding(4) var samp: sampler;

struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> V {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    var o: V;
    o.pos = vec4<f32>((p * 2.0 - 1.0) * u.scale.xy + u.shift.xy, 0.0, 1.0);
    let q = vec2<f32>(p.x - 0.5, 0.5 - p.y);
    o.uv = vec2<f32>(dot(u.turn.xy, q), dot(u.turn.zw, q)) + 0.5;
    return o;
}

@fragment
fn fs(i: V) -> @location(0) vec4<f32> {
    let y = textureSample(ty, samp, i.uv).r;
    let c = textureSample(tu, samp, i.uv).rg;
    let v = textureSample(tv, samp, i.uv).r;
    // scale.z = 1: semi-planar (U and V interleaved in one texture).
    let uv = select(vec2<f32>(c.r, v), c, u.scale.z > 0.5);
    let yuv = vec3<f32>(y, uv) + u.offset.xyz;
    let c1 = vec4<f32>(yuv, 1.0);
    let rgb = vec3<f32>(dot(u.rows[0], c1), dot(u.rows[1], c1), dot(u.rows[2], c1));
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
"#;

struct Planes {
    size: (u32, u32),
    format: PixelFormat,
    /// Imported from a DMA-BUF: not writable, replaced every frame.
    imported: bool,
    textures: [wgpu::Texture; 3],
    /// Buffers pictures from the CPU travel in, made with the first one.
    belt: Option<wgpu::util::StagingBelt>,
    bind: wgpu::BindGroup,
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

pub struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    /// What `uniforms` holds.
    uniforms_are: Option<Uniforms>,
    /// The next picture, not on the GPU yet.
    pending: Option<VideoFrame>,
    planes: Option<Planes>,
    /// How the picture is placed and coloured.
    pub view: View,
    /// Decoder pictures on screen now or still being drawn by the GPU.
    held: std::collections::VecDeque<std::sync::Arc<velo_core::DmaBuf>>,
    matrix: Matrix,
    semi_planar: bool,
    video_size: (u32, u32),
    adapter_name: String,
    has_r16: bool,
    ui: ui::UiPipeline,
    /// 1x1 stand-in for the unused third plane of semi-planar frames.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    dummy: wgpu::Texture,
}

impl Renderer {
    /// `display` is the windowing system's display connection (needed by
    /// the GL backend on Wayland); `target` is the window.
    pub fn new<D, T>(display: D, target: T, width: u32, height: u32) -> Result<Self, RenderError>
    where
        D: wgpu::wgt::WgpuHasDisplayHandle + Clone,
        T: Into<wgpu::SurfaceTarget<'static>> + Clone,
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
                    found = Some((surface, a));
                    break;
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        let (surface, adapter) = found.ok_or(RenderError::Adapter(last_err))?;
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

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                tex_entry(1),
                tex_entry(2),
                tex_entry(3),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("yuv"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(format.into())],
                compilation_options: Default::default(),
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("yuv"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("yuv"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let ui = ui::UiPipeline::new(&device, config.format);
        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("dummy plane"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        Ok(Self {
            ui,
            dummy,
            surface,
            device,
            queue,
            config,
            pipeline,
            layout,
            sampler,
            uniforms,
            uniforms_are: None,
            pending: None,
            planes: None,
            view: View::default(),
            held: Default::default(),
            matrix: yuv_matrix(ColorSpace::Bt709, false, 1.0),
            semi_planar: false,
            video_size: (0, 0),
            adapter_name,
            has_r16,
        })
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

    fn ensure_planes(&mut self, f: &VideoFrame) {
        if let Some(p) = &self.planes
            && p.size == (f.width, f.height)
            && p.format == f.format
            && !p.imported
        {
            return;
        }
        use wgpu::TextureFormat as T;
        let (luma, chroma) = match f.format {
            PixelFormat::I420 => (T::R8Unorm, T::R8Unorm),
            PixelFormat::I420P10 => (T::R16Unorm, T::R16Unorm),
            PixelFormat::Nv12 => (T::R8Unorm, T::Rg8Unorm),
            PixelFormat::P010 => (T::R16Unorm, T::Rg16Unorm),
        };
        let make = |w: u32, h: u32, tex_format: wgpu::TextureFormat| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("plane"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: tex_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let (cw, ch) = (f.width.div_ceil(2), f.height.div_ceil(2));
        let textures = if f.format.semi_planar() {
            // The third binding is unused; a 1x1 texture keeps the layout fixed.
            [make(f.width, f.height, luma), make(cw, ch, chroma), make(1, 1, T::R8Unorm)]
        } else {
            [make(f.width, f.height, luma), make(cw, ch, chroma), make(cw, ch, chroma)]
        };
        let views: Vec<_> = textures.iter().map(|t| t.create_view(&Default::default())).collect();
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[2]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.planes = Some(Planes { size: (f.width, f.height), format: f.format, imported: false, textures, belt: None, bind });
    }

    /// Whether frames can be shown straight from GPU memory (DMA-BUF).
    #[cfg(not(target_os = "linux"))]
    pub fn supports_dmabuf(&self) -> bool {
        false
    }

    /// Whether frames can be shown straight from GPU memory (DMA-BUF).
    #[cfg(target_os = "linux")]
    pub fn supports_dmabuf(&self) -> bool {
        // SAFETY: only reads the list of enabled extensions.
        let Some(dev) = (unsafe { self.device.as_hal::<wgpu::hal::api::Vulkan>() }) else { return false };
        let ext = dev.enabled_device_extensions();
        let has = |n: &str| ext.iter().any(|e| e.to_str() == Ok(n));
        has("VK_EXT_external_memory_dma_buf") && has("VK_EXT_image_drm_format_modifier") && has("VK_KHR_external_memory_fd")
    }

    #[cfg(target_os = "linux")]
    fn import_plane(
        &self,
        p: &velo_core::DmaBufPlane,
        w: u32,
        h: u32,
        format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture, String> {
        let fd = p.fd.try_clone().map_err(|e| format!("dup: {e}"))?;
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let hal_desc = wgpu::hal::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::wgt::TextureUses::RESOURCE,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            texture_binding_view_dimension: None,
            view_formats: vec![],
        };
        // SAFETY: the fd is a DMA-BUF exported by the VA driver for a picture
        // of this size; offset, pitch and modifier come from the same export.
        let raw = unsafe {
            let dev = self.device.as_hal::<wgpu::hal::api::Vulkan>().ok_or("not Vulkan")?;
            dev.texture_from_dmabuf_fd(fd, &hal_desc, p.modifier, p.pitch, p.offset)
                .map_err(|e| format!("import: {e}"))?
        };
        let desc = wgpu::TextureDescriptor {
            label: Some("dmabuf plane"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };
        // SAFETY: `raw` was created from `desc`; its contents are already
        // valid (decoded), so wgpu must not clear it.
        Ok(unsafe {
            self.device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
                raw,
                &desc,
                wgpu::wgt::TextureUses::UNINITIALIZED,
                true,
            )
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn upload_dmabuf(&mut self, _: &VideoFrame, _: &velo_core::DmaBuf) -> Result<(), String> {
        Err("DMA-BUFs exist on Linux only".into())
    }

    #[cfg(target_os = "linux")]
    fn upload_dmabuf(&mut self, f: &VideoFrame, d: &velo_core::DmaBuf) -> Result<(), String> {
        use wgpu::TextureFormat as T;
        if d.planes.len() < 2 {
            return Err("DMA-BUF frame without two planes".into());
        }
        let (luma, chroma) = match f.format {
            PixelFormat::P010 if self.has_r16 => (T::R16Unorm, T::Rg16Unorm),
            PixelFormat::Nv12 => (T::R8Unorm, T::Rg8Unorm),
            other => return Err(format!("{other:?} cannot be shown from a DMA-BUF")),
        };
        let y = self.import_plane(&d.planes[0], f.width, f.height, luma)?;
        let uv = self.import_plane(&d.planes[1], f.width.div_ceil(2), f.height.div_ceil(2), chroma)?;
        let dummy = self.dummy.clone();
        let views = [y.create_view(&Default::default()), uv.create_view(&Default::default()), dummy.create_view(&Default::default())];
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("yuv dmabuf"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&views[0]) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&views[1]) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&views[2]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        // Not worth caching per surface: Mesa ties every imported buffer that is
        // alive to each draw, so drawing would wait for pictures still being
        // decoded (measured: twice the GPU time, no less CPU).
        self.planes = Some(Planes { size: (f.width, f.height), format: f.format, imported: true, textures: [y, uv, dummy], belt: None, bind });
        Ok(())
    }

    /// The picture for the next [`Renderer::draw`]. It goes to the GPU only
    /// then: a hidden window is not drawn and so spends nothing on pictures.
    pub fn show(&mut self, f: VideoFrame) {
        self.video_size = (f.width, f.height);
        self.pending = Some(f);
    }

    fn upload_pending(&mut self) {
        if let Some(f) = self.pending.take() {
            self.upload(&f);
        }
    }

    fn upload(&mut self, f: &VideoFrame) {
        if let Some(d) = &f.gpu {
            // The shown one, and two before it for draws still in flight.
            self.held.push_back(d.clone());
            while self.held.len() > 3 {
                self.held.pop_front();
            }
            if let Err(e) = self.upload_dmabuf(f, d) {
                // Later frames come through the CPU instead.
                log::warn!("zero-copy disabled: {e}");
                velo_core::ZERO_COPY.store(false, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            self.matrix = yuv_matrix(f.color, f.full_range, 1.0);
            self.semi_planar = true;
            return;
        }
        if matches!(f.format, PixelFormat::I420P10 | PixelFormat::P010) && !self.has_r16 {
            log::warn!("10-bit frame dropped: GPU lacks 16-bit normalised textures");
            return;
        }
        self.ensure_planes(f);
        let planes = self.planes.as_mut().expect("planes just created");
        send_planes(&self.device, &self.queue, &mut planes.belt, &planes.textures, f);
        // I420P10 keeps 10-bit values in the low bits of 16-bit texels; P010
        // keeps them in the high bits, which unorm sampling already scales.
        let k = if f.format == PixelFormat::I420P10 { 65535.0 / 1023.0 } else { 1.0 };
        self.matrix = yuv_matrix(f.color, f.full_range, k);
        self.semi_planar = f.format.semi_planar();
    }

    fn write_uniforms(&mut self) {
        self.write_uniforms_for(self.view, (self.config.width, self.config.height));
    }

    fn write_uniforms_for(&mut self, view: View, target: (u32, u32)) {
        let place = view.place(self.video_size, target);
        let mode = if self.semi_planar { 1.0 } else { 0.0 };
        let (rows, offset) = self.matrix;
        let new = Uniforms {
            rows: view.tone.apply(rows),
            offset,
            scale: [place.scale.0, place.scale.1, mode, 0.0],
            shift: [place.shift.0, place.shift.1, 0.0, 0.0],
            turn: view.turn.matrix(),
        };
        if self.uniforms_are != Some(new) {
            self.uniforms_are = Some(new);
            self.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&new));
        }
    }

    /// Moves a zoomed-in picture by a fraction of the window's half-size.
    pub fn pan(&self, view: &mut View, d: (f32, f32)) {
        view.pan_by(d, self.video_size, (self.config.width, self.config.height));
    }

    /// Forgets the picture (the video was closed), which frees its memory.
    pub fn forget_video(&mut self) {
        self.pending = None;
        self.planes = None;
        self.held.clear();
    }

    /// Reads the current picture back at its full size, without controls,
    /// zoom or black bars. `None` when there is no picture or the GPU fails.
    pub fn capture(&mut self) -> Option<Shot> {
        self.upload_pending();
        self.planes.as_ref()?;
        let max = self.device.limits().max_texture_dimension_2d;
        let whole = View { zoom: 1.0, pan: (0.0, 0.0), aspect: Aspect::Fit, ..self.view };
        let (width, height) = whole.shown_size(self.video_size);
        let (width, height) = ((width.round() as u32).clamp(1, max), (height.round() as u32).clamp(1, max));
        self.write_uniforms_for(View { aspect: Aspect::Stretch, ..whole }, (width, height));
        let target = make_target(&self.device, self.config.format, (width, height));
        read_back(&self.device, &self.queue, &target, |pass| {
            if let Some(p) = &self.planes {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &p.bind, &[]);
                pass.draw(0..4, 0..1);
            }
        })
    }

    /// Draws the current frame (or black) with `overlay` on top. `pre_present`
    /// runs just before the frame is handed to the compositor (winit uses it
    /// to throttle redraws). Returns false if the surface was not ready; the
    /// caller should redraw later.
    pub fn draw(&mut self, overlay: &mut ui::Painter, pre_present: impl FnOnce()) -> bool {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return false;
            }
            _ => return false,
        };
        self.upload_pending();
        if self.planes.is_some() {
            // The window may have been resized since the last upload.
            self.write_uniforms();
        }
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
            if let Some(p) = &self.planes {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &p.bind, &[]);
                pass.draw(0..4, 0..1);
            }
            self.ui.draw(&mut pass, overlay);
        }
        self.queue.submit([enc.finish()]);
        pre_present();
        self.queue.present(frame);
        true
    }
}

/// Copies a picture in memory to the textures of its planes.
fn send_planes(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    belt: &mut Option<wgpu::util::StagingBelt>,
    textures: &[wgpu::Texture; 3],
    f: &VideoFrame,
) {
    const ROW: wgpu::BufferSize = wgpu::BufferSize::new(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64).unwrap();
    // Buffers are used again and again: a new one for every picture, as
    // `Queue::write_texture` makes, costs almost twice the time at 4K.
    let whole: usize = f.planes.iter().map(Vec::len).sum();
    let belt = belt.get_or_insert_with(|| {
        wgpu::util::StagingBelt::new(device.clone(), (whole as u64 * 9 / 8).next_multiple_of(ROW.get()))
    });
    let mut enc = device.create_command_encoder(&Default::default());
    let (cw, ch) = (f.width.div_ceil(2), f.height.div_ceil(2));
    let sample = f.format.bytes_per_sample();
    let chroma = if f.format.semi_planar() { 2 * sample } else { sample };
    let sizes = [(f.width, f.height, sample), (cw, ch, chroma), (cw, ch, chroma)];
    let used = if f.format.semi_planar() { 2 } else { 3 };
    for (i, (w, h, pixel)) in sizes.into_iter().enumerate().take(used) {
        let row = w as usize * pixel;
        let pitch = row.next_multiple_of(ROW.get() as usize);
        let Some(size) = wgpu::BufferSize::new((pitch * h as usize) as u64) else { continue };
        let place = belt.allocate(size, ROW);
        let Ok(mut to) = place.get_mapped_range_mut() else { continue };
        for (y, line) in f.planes[i].chunks(f.strides[i]).take(h as usize).enumerate() {
            to.slice(y * pitch..y * pitch + row).copy_from_slice(&line[..row]);
        }
        drop(to);
        let layout = wgpu::TexelCopyBufferLayout {
            offset: place.offset(),
            bytes_per_row: Some(pitch as u32),
            rows_per_image: None,
        };
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo { buffer: place.buffer(), layout },
            textures[i].as_image_copy(),
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    belt.finish();
    queue.submit([enc.finish()]);
    belt.recall();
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

    fn apply(m: &Matrix, y: f32, u: f32, v: f32) -> [f32; 3] {
        let s = [y + m.1[0], u + m.1[1], v + m.1[2]];
        m.0.map(|r| r[0] * s[0] + r[1] * s[1] + r[2] * s[2])
    }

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

    #[test]
    fn limited_range_white_and_black() {
        let m = yuv_matrix(ColorSpace::Bt709, false, 1.0);
        let white = apply(&m, 235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
        let black = apply(&m, 16.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
        for c in white {
            assert!((c - 1.0).abs() < 1e-4);
        }
        for c in black {
            assert!(c.abs() < 1e-4);
        }
    }

    #[test]
    fn bt709_pure_red() {
        // 8-bit limited-range BT.709 red: Y=63, Cb=102, Cr=240.
        let m = yuv_matrix(ColorSpace::Bt709, false, 1.0);
        let [r, g, b] = apply(&m, 63.0 / 255.0, 102.0 / 255.0, 240.0 / 255.0);
        assert!((r - 1.0).abs() < 0.01 && g.abs() < 0.01 && b.abs() < 0.01, "{r} {g} {b}");
    }

    #[test]
    fn ten_bit_scaling_matches_eight_bit() {
        let m8 = yuv_matrix(ColorSpace::Bt709, false, 1.0);
        let m10 = yuv_matrix(ColorSpace::Bt709, false, 65535.0 / 1023.0);
        let s = |v: f32| v * 4.0 / 65535.0; // 8-bit code -> 10-bit code -> 16-bit unorm
        let a = apply(&m8, 180.0 / 255.0, 90.0 / 255.0, 200.0 / 255.0);
        let b = apply(&m10, s(180.0), s(90.0), s(200.0));
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 0.01, "{a:?} {b:?}");
        }
    }

    /// Pictures arrive whole, whatever their width and padding, also when the
    /// buffers they travel in are used again.
    #[test]
    fn pictures_arrive_in_the_textures() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            return eprintln!("skip: no GPU");
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        for (width, height, pad) in [(333u32, 77u32, 11usize), (512, 64, 0)] {
            let texture = |w, h| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                })
            };
            let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
            let textures = [texture(width, height), texture(cw, ch), texture(cw, ch)];
            let mut belt = None;
            for round in 0..5u8 {
                let strides = [width as usize + pad, cw as usize + pad, cw as usize + pad];
                let value = |i: usize, at: usize| (at * 7 + i * 50) as u8 ^ round;
                let plane = |i: usize, h: u32| (0..strides[i] * h as usize).map(|at| value(i, at)).collect::<Vec<u8>>();
                let f = VideoFrame {
                    pts: 0,
                    width,
                    height,
                    format: PixelFormat::I420,
                    planes: [plane(0, height), plane(1, ch), plane(2, ch)],
                    strides,
                    gpu: None,
                    color: ColorSpace::Bt709,
                    full_range: false,
                };
                send_planes(&device, &queue, &mut belt, &textures, &f);
                for (i, t) in textures.iter().enumerate() {
                    let (w, h) = (t.width() as usize, t.height() as usize);
                    let pitch = w.next_multiple_of(256);
                    let out = device.create_buffer(&wgpu::BufferDescriptor {
                        label: None,
                        size: (pitch * h) as u64,
                        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                        mapped_at_creation: false,
                    });
                    let mut enc = device.create_command_encoder(&Default::default());
                    let layout =
                        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(pitch as u32), rows_per_image: None };
                    let to = wgpu::TexelCopyBufferInfo { buffer: &out, layout };
                    enc.copy_texture_to_buffer(t.as_image_copy(), to, t.size());
                    queue.submit([enc.finish()]);
                    out.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
                    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    let got = out.slice(..).get_mapped_range().unwrap();
                    for y in 0..h {
                        let want: Vec<u8> = (0..w).map(|x| value(i, y * strides[i] + x)).collect();
                        assert_eq!(&got[y * pitch..y * pitch + w], &want[..], "{width}x{height} plane {i} row {y}");
                    }
                }
            }
        }
    }
}
