//! Kinora video renderer.
//!
//! A small wgpu pipeline that uploads decoded [`VideoFrame`]s (NV12, I420, I010, P010, RGBA8) into
//! reusable GPU textures and converts YUV->RGB in a fragment shader, honouring BT.601/709/2020 and
//! limited/full range, with aspect-correct letterboxing and optional bicubic scaling.
//!
//! The renderer uses the `wgpu::Device` and `wgpu::Queue` supplied by iced's shader widget.
//! The [`widget`] module connects the decoder's frame feed to that widget.
//!
//! Ten-bit inputs are rendered as SDR.

pub mod widget;

#[cfg(target_os = "linux")]
mod dmabuf;

use bytemuck::{Pod, Zeroable};
use kinora_core::{ColorRange, ColorSpace, PixelFormat, VideoFrame};

/// Scaling filter used when the video is not shown 1:1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scaling {
    /// Hardware bilinear.
    Linear,
    /// Catmull-Rom (9 bilinear taps), sharper when upscaling. Falls back to linear at 1:1.
    #[default]
    Bicubic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadError {
    /// Zero-sized frame.
    Empty,
    /// The pixel format is not supported by the renderer.
    Unsupported(PixelFormat),
    /// A plane is missing, or too short for its stride/size.
    BadPlane { plane: usize },
    /// Frame dimensions exceed the device's texture limit.
    TooLarge,
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "empty frame"),
            Self::Unsupported(p) => write!(f, "unsupported pixel format {p:?}"),
            Self::BadPlane { plane } => write!(f, "plane {plane} is missing or too short"),
            Self::TooLarge => write!(f, "frame larger than the GPU texture limit"),
        }
    }
}

impl std::error::Error for UploadError {}

/// YUV->RGB constants for a color space/range pair (see `video.wgsl`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YuvParams {
    /// `[y_offset, y_scale, chroma_offset, chroma_scale]`
    pub yuv: [f32; 4],
    /// `[Cr->R, Cb->G, Cr->G, Cb->B]`
    pub coef: [f32; 4],
}

impl YuvParams {
    pub fn new(space: ColorSpace, range: ColorRange) -> Self {
        let (kr, kb) = match space {
            ColorSpace::Bt601 => (0.299f32, 0.114f32),
            ColorSpace::Bt709 => (0.2126, 0.0722),
            ColorSpace::Bt2020 => (0.2627, 0.0593),
        };
        let kg = 1.0 - kr - kb;
        let rv = 2.0 * (1.0 - kr);
        let bu = 2.0 * (1.0 - kb);
        let (y_off, y_scale, c_scale) = match range {
            ColorRange::Limited => (16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0),
            ColorRange::Full => (0.0, 1.0, 1.0),
        };
        Self {
            yuv: [y_off, y_scale, 128.0 / 255.0, c_scale],
            coef: [rv, bu * kb / kg, rv * kr / kg, bu],
        }
    }

    /// CPU reference conversion of a normalized (0..=1) YCbCr sample, used by tests.
    pub fn convert(&self, y: f32, cb: f32, cr: f32) -> [f32; 3] {
        let yy = (y - self.yuv[0]) * self.yuv[1];
        let u = (cb - self.yuv[2]) * self.yuv[3];
        let v = (cr - self.yuv[2]) * self.yuv[3];
        [
            yy + self.coef[0] * v,
            yy - self.coef[1] * u - self.coef[2] * v,
            yy + self.coef[3] * u,
        ]
    }
}

/// True when at least one Vulkan driver manifest (ICD) is installed in the standard locations.
fn vulkan_driver_installed() -> bool {
    let has_json = |dir: &str| {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        })
    };
    [
        "/usr/share/vulkan/icd.d",
        "/etc/vulkan/icd.d",
        "/usr/local/share/vulkan/icd.d",
    ]
    .into_iter()
    .any(has_json)
}

/// Use EGL on supported Linux desktops for direct VAAPI rendering. Otherwise prefer the native
/// GPU API (Vulkan, DX12 or Metal). Respect an explicit `WGPU_BACKEND` override.
///
/// Must be called at the very start of `main`, before any other thread exists.
pub fn prefer_native_backend() {
    if std::env::var_os("WGPU_BACKEND").is_some() {
        return;
    }
    let backend = if cfg!(target_os = "windows") {
        "dx12"
    } else if cfg!(target_vendor = "apple") {
        "metal"
    } else if linux_egl_video_desktop() {
        "gl"
    } else if vulkan_driver_installed() {
        "vulkan"
    } else {
        // No Vulkan driver: let wgpu fall back to OpenGL as usual.
        return;
    };
    // SAFETY: called first thing in `main` while the process is single-threaded, so no other
    // thread can read or write the environment concurrently.
    unsafe { std::env::set_var("WGPU_BACKEND", backend) };
}

fn linux_egl_video_desktop() -> bool {
    // EGL and winit must agree on the window system. Limit the automatic preference to
    // native Wayland on a single Intel GPU, where both VAAPI and Mesa use the same device.
    if !cfg!(target_os = "linux")
        || std::env::var_os("WAYLAND_DISPLAY").is_none_or(|display| display.is_empty())
    {
        return false;
    }
    let Ok(devices) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    let mut render_nodes = devices
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"));
    let Some(node) = render_nodes
        .next()
        .filter(|_| render_nodes.next().is_none())
    else {
        return false;
    };
    let driver = std::fs::read_link(node.path().join("device/driver")).ok();
    matches!(
        driver.as_deref().and_then(std::path::Path::file_name),
        Some(driver) if driver == "i915" || driver == "xe"
    )
}

/// DMA-BUF playback is supported by the Linux EGL video renderer.
#[cfg(target_os = "linux")]
pub fn prefer_dmabuf_playback() -> bool {
    wgpu::Backends::from_env() == Some(wgpu::Backends::GL)
}

/// Aspect-correct (contain) destination rectangle as fractions of the viewport:
/// `[x0, y0, x1, y1]`, origin top-left.
pub fn letterbox(video_w: f32, video_h: f32, view_w: f32, view_h: f32) -> [f32; 4] {
    if video_w <= 0.0 || video_h <= 0.0 || view_w <= 0.0 || view_h <= 0.0 {
        return [0.0; 4];
    }
    let video_aspect = video_w / video_h;
    let view_aspect = view_w / view_h;
    let (w, h) = if video_aspect > view_aspect {
        (1.0, view_aspect / video_aspect)
    } else {
        (video_aspect / view_aspect, 1.0)
    };
    [
        (1.0 - w) * 0.5,
        (1.0 - h) * 0.5,
        (1.0 + w) * 0.5,
        (1.0 + h) * 0.5,
    ]
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
struct Params {
    dest: [f32; 4],
    tex: [f32; 4],
    yuv: [f32; 4],
    coef: [f32; 4],
    view: [f32; 4],
    flags: [u32; 4],
}

const MODE_NV12: u32 = 0;
const MODE_I420: u32 = 1;
const MODE_RGBA: u32 = 2;
const MODE_P010: u32 = 3;
const MODE_I010: u32 = 4;

struct Targets {
    format: PixelFormat,
    width: u32,
    height: u32,
    tex: Vec<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
    imported: bool,
}

/// GPU video renderer. Create once per device; call [`upload`](Self::upload) for each new frame and
/// [`prepare`](Self::prepare) + [`draw`](Self::draw) on every redraw.
pub struct VideoRenderer {
    device: wgpu::Device,
    pipelines: [Option<wgpu::RenderPipeline>; 4],
    active_pipeline: usize,
    target_format: wgpu::TextureFormat,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    params_buf: wgpu::Buffer,
    last_params: Option<Params>,
    dummy: wgpu::TextureView,
    max_dim: u32,
    targets: Option<Targets>,
    #[cfg(target_os = "linux")]
    dmabuf: std::sync::OnceLock<Option<dmabuf::Importer>>,
    yuv: YuvParams,
    mode: u32,
    visible: bool,
}

impl std::fmt::Debug for VideoRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoRenderer")
            .field(
                "frame",
                &self.targets.as_ref().map(|t| (t.format, t.width, t.height)),
            )
            .finish_non_exhaustive()
    }
}

impl VideoRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kinora-video"),
            source: wgpu::ShaderSource::Wgsl(include_str!("video.wgsl").into()),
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
            label: Some("kinora-video-bgl"),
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
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kinora-video-pl"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kinora-video-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kinora-video-params"),
            size: std::mem::size_of::<Params>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_tex = create_texture(
            device,
            "kinora-video-dummy",
            1,
            1,
            wgpu::TextureFormat::R8Unorm,
        );
        queue.write_texture(
            dummy_tex.as_image_copy(),
            &[0],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(1),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy = dummy_tex.create_view(&Default::default());
        Self {
            device: device.clone(),
            pipelines: [None, None, None, None],
            active_pipeline: 0,
            target_format,
            shader,
            pipeline_layout,
            layout,
            sampler,
            params_buf,
            last_params: None,
            dummy,
            max_dim: device.limits().max_texture_dimension_2d,
            targets: None,
            #[cfg(target_os = "linux")]
            dmabuf: std::sync::OnceLock::new(),
            yuv: YuvParams::new(ColorSpace::Bt709, ColorRange::Limited),
            mode: MODE_NV12,
            visible: false,
        }
    }

    /// Dimensions and format of the currently uploaded frame, if any.
    pub fn current(&self) -> Option<(PixelFormat, u32, u32)> {
        self.targets.as_ref().map(|t| (t.format, t.width, t.height))
    }

    /// Hide the video (e.g. when playback stops); keeps textures allocated.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    fn clear_frame(&mut self) {
        self.visible = false;
        self.targets = None;
    }

    /// Upload a frame into the (reused) textures. Textures are recreated only if the size or
    /// pixel format changed.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
    ) -> Result<(), UploadError> {
        let (w, h) = (frame.width, frame.height);
        if w == 0 || h == 0 {
            return Err(UploadError::Empty);
        }
        if w > self.max_dim || h > self.max_dim {
            return Err(UploadError::TooLarge);
        }
        let imported = self.import_planes(device, frame);
        if let Some(tex) = imported {
            self.targets = Some(self.bind_targets(device, frame, tex, true));
        } else {
            self.upload_cpu_planes(device, queue, frame)?;
        }
        self.mode = match frame.format {
            PixelFormat::Nv12 => MODE_NV12,
            PixelFormat::I420 => MODE_I420,
            PixelFormat::P010 => MODE_P010,
            PixelFormat::I010 => MODE_I010,
            PixelFormat::Rgba8 => MODE_RGBA,
        };
        self.yuv = YuvParams::new(frame.color_space, frame.color_range);
        self.visible = true;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn import_planes(
        &self,
        device: &wgpu::Device,
        frame: &VideoFrame,
    ) -> Option<Vec<wgpu::Texture>> {
        let surface = frame.dmabuf.as_ref()?;
        let textures = self
            .dmabuf
            .get_or_init(|| dmabuf::Importer::new(device))
            .as_ref()
            .and_then(|importer| {
                importer.import(device, surface, frame.format, frame.width, frame.height)
            });
        if textures.is_none() {
            // Future frames from this decoder go through the regular download path.
            surface.disable_import();
            tracing::debug!(format = ?frame.format, "DMA-BUF import unavailable; using CPU transfer");
        } else if !self
            .targets
            .as_ref()
            .is_some_and(|targets| targets.imported)
        {
            tracing::info!(format = ?frame.format, "presenting VAAPI surfaces through EGL DMA-BUF");
        }
        textures
    }

    #[cfg(not(target_os = "linux"))]
    fn import_planes(
        &self,
        _device: &wgpu::Device,
        _frame: &VideoFrame,
    ) -> Option<Vec<wgpu::Texture>> {
        None
    }

    fn upload_cpu_planes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
    ) -> Result<(), UploadError> {
        let (w, h) = (frame.width, frame.height);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        // (texture format, width, height, bytes per texel) per plane.
        let specs: &[(wgpu::TextureFormat, u32, u32, u32)] = match frame.format {
            PixelFormat::Nv12 => &[
                (wgpu::TextureFormat::R8Unorm, w, h, 1),
                (wgpu::TextureFormat::Rg8Unorm, cw, ch, 2),
            ],
            PixelFormat::I420 => &[
                (wgpu::TextureFormat::R8Unorm, w, h, 1),
                (wgpu::TextureFormat::R8Unorm, cw, ch, 1),
                (wgpu::TextureFormat::R8Unorm, cw, ch, 1),
            ],
            PixelFormat::P010 => &[
                (wgpu::TextureFormat::Rg8Unorm, w, h, 2),
                (wgpu::TextureFormat::Rgba8Unorm, cw, ch, 4),
            ],
            PixelFormat::I010 => &[
                (wgpu::TextureFormat::Rg8Unorm, w, h, 2),
                (wgpu::TextureFormat::Rg8Unorm, cw, ch, 2),
                (wgpu::TextureFormat::Rg8Unorm, cw, ch, 2),
            ],
            PixelFormat::Rgba8 => &[(wgpu::TextureFormat::Rgba8Unorm, w, h, 4)],
        };
        // Validate before touching GPU state.
        let planes = frame.cpu_planes();
        if planes.len() < specs.len() {
            return Err(UploadError::BadPlane {
                plane: planes.len(),
            });
        }
        for (i, &(_, pw, ph, bpp)) in specs.iter().enumerate() {
            let p = &planes[i];
            let row = (pw * bpp) as usize;
            let need = (ph as usize - 1) * p.stride as usize + row;
            if (p.stride as usize) < row || p.data.len() < need {
                return Err(UploadError::BadPlane { plane: i });
            }
        }

        let reuse = matches!(&self.targets, Some(t) if !t.imported && t.format == frame.format && t.width == w && t.height == h);
        if !reuse {
            let tex: Vec<wgpu::Texture> = specs
                .iter()
                .enumerate()
                .map(|(i, &(f, pw, ph, _))| {
                    create_texture(
                        device,
                        ["kinora-p0", "kinora-p1", "kinora-p2"][i],
                        pw,
                        ph,
                        f,
                    )
                })
                .collect();
            self.targets = Some(self.bind_targets(device, frame, tex, false));
        }
        let targets = self.targets.as_ref().expect("targets just created");
        for (i, &(_, pw, ph, _)) in specs.iter().enumerate() {
            let p = &planes[i];
            queue.write_texture(
                targets.tex[i].as_image_copy(),
                &p.data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(p.stride),
                    rows_per_image: Some(ph),
                },
                wgpu::Extent3d {
                    width: pw,
                    height: ph,
                    depth_or_array_layers: 1,
                },
            );
        }
        Ok(())
    }

    fn bind_targets(
        &self,
        device: &wgpu::Device,
        frame: &VideoFrame,
        tex: Vec<wgpu::Texture>,
        imported: bool,
    ) -> Targets {
        let views: Vec<wgpu::TextureView> = tex
            .iter()
            .map(|t| t.create_view(&Default::default()))
            .collect();
        let v = |i: usize| views.get(i).unwrap_or(&self.dummy);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kinora-video-bg"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(v(0)),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(v(1)),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(v(2)),
                },
            ],
        });
        Targets {
            format: frame.format,
            width: frame.width,
            height: frame.height,
            tex,
            bind_group,
            imported,
        }
    }

    /// Update the uniform buffer for the viewport the video will be drawn into.
    /// `view_logical` is the widget size (for aspect), `view_physical` the pixel size (to detect 1:1).
    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        view_logical: (f32, f32),
        view_physical: (f32, f32),
        scaling: Scaling,
        corner_radius_px: f32,
    ) {
        self.prepare_mirrored(
            queue,
            view_logical,
            view_physical,
            scaling,
            corner_radius_px,
            false,
        );
    }

    /// [`prepare`](Self::prepare) with an optional horizontal mirror (self-view camera tiles).
    pub fn prepare_mirrored(
        &mut self,
        queue: &wgpu::Queue,
        view_logical: (f32, f32),
        view_physical: (f32, f32),
        scaling: Scaling,
        corner_radius_px: f32,
        mirror: bool,
    ) {
        let Some(t) = &self.targets else { return };
        let (w, h) = (t.width as f32, t.height as f32);
        let dest = letterbox(w, h, view_logical.0, view_logical.1);
        let dest_px_w = (dest[2] - dest[0]) * view_physical.0;
        let dest_px_h = (dest[3] - dest[1]) * view_physical.1;
        let one_to_one = (dest_px_w - w).abs() < 0.75 && (dest_px_h - h).abs() < 0.75;
        let cubic = scaling == Scaling::Bicubic && !one_to_one;
        let rounded = corner_radius_px > 0.0;
        self.prepare_pipeline(rounded, cubic);
        let params = Params {
            dest,
            tex: [w, h, 1.0 / w, 1.0 / h],
            yuv: self.yuv.yuv,
            coef: self.yuv.coef,
            view: [view_physical.0, view_physical.1, corner_radius_px, 0.0],
            flags: [self.mode, mirror as u32, 0, 0],
        };
        // Queue writes allocate staging memory. The same uniforms apply to most frames in
        // a video, and can stay in the GPU buffer until the colour or geometry changes.
        if self.last_params != Some(params) {
            queue.write_buffer(&self.params_buf, 0, bytemuck::bytes_of(&params));
            self.last_params = Some(params);
        }
    }

    fn prepare_pipeline(&mut self, rounded: bool, cubic: bool) {
        self.active_pipeline = 2 * usize::from(rounded) + usize::from(cubic);
        self.pipelines[self.active_pipeline].get_or_insert_with(|| {
            create_pipeline(
                &self.device,
                &self.shader,
                &self.pipeline_layout,
                self.target_format,
                rounded,
                cubic,
            )
        });
    }

    /// Draw into a render pass whose viewport is already the target rectangle. Returns whether
    /// anything was drawn.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) -> bool {
        match (
            &self.targets,
            self.visible,
            &self.pipelines[self.active_pipeline],
        ) {
            (Some(t), true, Some(pipeline)) => {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &t.bind_group, &[]);
                pass.draw(0..4, 0..1);
                true
            }
            _ => false,
        }
    }
}

fn create_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    rounded: bool,
    cubic: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kinora-video"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &[
                    ("rounded", f64::from(rounded)),
                    ("cubic", f64::from(cubic)),
                    ("srgb_target", f64::from(format.is_srgb())),
                ],
                ..Default::default()
            },
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: rounded.then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    })
}

fn create_texture(
    device: &wgpu::Device,
    label: &str,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
    }

    #[test]
    fn limited_range_black_and_white() {
        for cs in [ColorSpace::Bt601, ColorSpace::Bt709, ColorSpace::Bt2020] {
            let p = YuvParams::new(cs, ColorRange::Limited);
            assert!(close(
                p.convert(16.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0),
                [0.0; 3]
            ));
            assert!(close(
                p.convert(235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0),
                [1.0; 3]
            ));
        }
    }

    #[test]
    fn full_range_white_and_red() {
        let p = YuvParams::new(ColorSpace::Bt709, ColorRange::Full);
        assert!(close(p.convert(1.0, 0.50196, 0.50196), [1.0; 3]));
        // Pure red in BT.709 full range: Y = 0.2126, Cb = -0.1146 + .5, Cr = 1.0 (clamped to 0.5 + 0.5)
        let y = 0.2126;
        let cb = 0.5 - 0.2126 / 1.8556 + 0.00196;
        let cr = 1.0;
        assert!(close(p.convert(y, cb, cr), [1.0, 0.0, 0.0]));
    }

    #[test]
    fn matrices_differ() {
        let a = YuvParams::new(ColorSpace::Bt601, ColorRange::Limited);
        let b = YuvParams::new(ColorSpace::Bt709, ColorRange::Limited);
        assert_ne!(a.coef, b.coef);
    }

    #[test]
    fn letterbox_wide_video_in_square() {
        let r = letterbox(1920.0, 1080.0, 100.0, 100.0);
        assert_eq!(r[0], 0.0);
        assert_eq!(r[2], 1.0);
        let h = r[3] - r[1];
        assert!((h - 0.5625).abs() < 1e-4);
        assert!((r[1] + r[3] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn letterbox_tall_video_in_wide_view() {
        let r = letterbox(1000.0, 2000.0, 400.0, 200.0);
        assert_eq!((r[1], r[3]), (0.0, 1.0));
        assert!((r[2] - r[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn letterbox_degenerate() {
        assert_eq!(letterbox(0.0, 10.0, 1.0, 1.0), [0.0; 4]);
    }
}
