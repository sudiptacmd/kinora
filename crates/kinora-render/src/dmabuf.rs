//! Imports separate VAAPI planes into wgpu's Linux EGL context.

use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::ptr;
use std::sync::Arc;

use glow::HasContext;
use kinora_core::{DmaBufFrame, DmaBufPlane, PixelFormat};
use wgpu::hal::{self, api::Gles};

const DRM_FORMAT_R8: u32 = u32::from_le_bytes(*b"R8  ");
const DRM_FORMAT_R16: u32 = u32::from_le_bytes(*b"R16 ");
const DRM_FORMAT_GR88: u32 = u32::from_le_bytes(*b"GR88");
const DRM_FORMAT_GR1616: u32 = u32::from_le_bytes(*b"GR32");
const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
const DRM_FORMAT_MOD_INVALID: u64 = (1 << 56) - 1;
const INTEL_X_TILED: u64 = (1 << 56) | 1;
const INTEL_YF_TILED: u64 = (1 << 56) | 3;

const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_NONE: i32 = 0x3038;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: i32 = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: i32 = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: i32 = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: i32 = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: i32 = 0x3444;

type CreateImage = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u32,
    *mut c_void,
    *const i32,
) -> *mut c_void;
type DestroyImage = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type BindImage = unsafe extern "system" fn(u32, *mut c_void);

pub(super) struct Importer {
    create_image: CreateImage,
    destroy_image: DestroyImage,
    bind_image: BindImage,
    has_modifiers: bool,
}

impl Importer {
    pub(super) fn new(device: &wgpu::Device) -> Option<Self> {
        // SAFETY: The borrowed HAL device is used only for queries and context access.
        let hal_device = unsafe { device.as_hal::<Gles>() }?;
        let context = hal_device.context();
        let egl = context.egl_instance()?;
        let display = *context.raw_display()?;
        let extensions = egl.query_string(Some(display), EGL_EXTENSIONS).ok()?;
        let extensions = extensions.to_str().ok()?;
        let has = |ext| extensions.split_ascii_whitespace().any(|part| part == ext);
        if !has("EGL_EXT_image_dma_buf_import") || !has("EGL_KHR_image_base") {
            return None;
        }
        if !context
            .lock()
            .supported_extensions()
            .contains("GL_OES_EGL_image")
        {
            return None;
        }
        let create_image = egl.get_proc_address("eglCreateImageKHR")?;
        let destroy_image = egl.get_proc_address("eglDestroyImageKHR")?;
        let bind_image = egl.get_proc_address("glEGLImageTargetTexture2DOES")?;
        // SAFETY: The named EGL and GLES extension entry points have the ABI and signatures
        // specified by EGL_KHR_image_base and GL_OES_EGL_image.
        Some(unsafe {
            Self {
                create_image: std::mem::transmute::<extern "system" fn(), CreateImage>(
                    create_image,
                ),
                destroy_image: std::mem::transmute::<extern "system" fn(), DestroyImage>(
                    destroy_image,
                ),
                bind_image: std::mem::transmute::<extern "system" fn(), BindImage>(bind_image),
                has_modifiers: has("EGL_EXT_image_dma_buf_import_modifiers"),
            }
        })
    }

    pub(super) fn import(
        &self,
        device: &wgpu::Device,
        source: &Arc<dyn DmaBufFrame>,
        format: PixelFormat,
        width: u32,
        height: u32,
    ) -> Option<Vec<wgpu::Texture>> {
        let [mut y, mut uv] = source.drm_planes()?;
        let (y_format, uv_format) = match format {
            PixelFormat::Nv12 if y.fourcc == DRM_FORMAT_R8 && uv.fourcc == DRM_FORMAT_GR88 => {
                (wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm)
            }
            PixelFormat::P010
                if y.fourcc == DRM_FORMAT_R16
                    && uv.fourcc == DRM_FORMAT_GR1616
                    && byte_addressed_modifier(y.modifier)
                    && byte_addressed_modifier(uv.modifier) =>
            {
                // Iced's wgpu device has no 16-bit normalized texture feature. Ask EGL
                // for 8-bit interleaved views with the same bytes per texel, just like the
                // ordinary P010 uploader. These modifiers tile by bytes per texel and
                // do not store format-specific compression data.
                y.fourcc = DRM_FORMAT_GR88;
                uv.fourcc = DRM_FORMAT_ABGR8888;
                (
                    wgpu::TextureFormat::Rg8Unorm,
                    wgpu::TextureFormat::Rgba8Unorm,
                )
            }
            _ => return None,
        };
        // SAFETY: We use the borrowed HAL device to import new textures into its EGL context.
        let hal_device = unsafe { device.as_hal::<Gles>() }?;
        let context = hal_device.context();
        let display = context.raw_display()?.as_ptr();
        let chroma = (width.div_ceil(2), height.div_ceil(2));
        let raw = {
            let gl = context.lock();
            let y = self.import_plane(&gl, display, y, width, height)?;
            let Some(uv) = self.import_plane(&gl, display, uv, chroma.0, chroma.1) else {
                // SAFETY: The EGL context is current and the unshared GL texture is ours.
                unsafe { gl.delete_texture(y) };
                return None;
            };
            [y, uv]
        };

        let storage = Arc::new(ImportedTextures {
            device: device.clone(),
            raw,
            _surface: Arc::clone(source),
        });
        let textures = [
            (raw[0], width, height, y_format),
            (raw[1], chroma.0, chroma.1, uv_format),
        ];
        Some(
            textures
                .into_iter()
                .map(|(name, width, height, format)| {
                    let size = wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    };
                    let held = Arc::clone(&storage);
                    // SAFETY: EGL imported a fully initialized plane into this device's GL
                    // context. The EGL FourCCs match the respective wgpu formats.
                    // Both names and the decoded VA surface live through both HAL callbacks.
                    unsafe {
                        let texture = hal_device.texture_from_raw(
                            name.0,
                            &hal::TextureDescriptor {
                                label: Some("kinora-dmabuf-plane"),
                                size,
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format,
                                usage: wgpu::TextureUses::RESOURCE,
                                memory_flags: hal::MemoryFlags::empty(),
                                view_formats: Vec::new(),
                            },
                            Some(Box::new(move || drop(held))),
                        );
                        device.create_texture_from_hal::<Gles>(
                            texture,
                            &wgpu::TextureDescriptor {
                                label: Some("kinora-dmabuf-plane"),
                                size,
                                mip_level_count: 1,
                                sample_count: 1,
                                dimension: wgpu::TextureDimension::D2,
                                format,
                                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                                view_formats: &[],
                            },
                        )
                    }
                })
                .collect(),
        )
    }

    fn import_plane(
        &self,
        gl: &glow::Context,
        display: *mut c_void,
        plane: DmaBufPlane<'_>,
        width: u32,
        height: u32,
    ) -> Option<glow::NativeTexture> {
        if !self.has_modifiers && plane.modifier != 0 && plane.modifier != DRM_FORMAT_MOD_INVALID {
            return None;
        }
        let mut attrs = [
            EGL_WIDTH,
            i32::try_from(width).ok()?,
            EGL_HEIGHT,
            i32::try_from(height).ok()?,
            EGL_LINUX_DRM_FOURCC_EXT,
            plane.fourcc as i32,
            EGL_DMA_BUF_PLANE0_FD_EXT,
            plane.fd.as_raw_fd(),
            EGL_DMA_BUF_PLANE0_OFFSET_EXT,
            i32::try_from(plane.offset).ok()?,
            EGL_DMA_BUF_PLANE0_PITCH_EXT,
            i32::try_from(plane.stride).ok()?,
            EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
            plane.modifier as i32,
            EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
            (plane.modifier >> 32) as i32,
            EGL_NONE,
        ];
        if !self.has_modifiers || plane.modifier == DRM_FORMAT_MOD_INVALID {
            // With an implicit modifier the driver determines the layout from the buffer.
            attrs[12] = EGL_NONE;
        }

        // SAFETY: The caller holds the current EGL context lock. `display` is its display;
        // the dma-buf fd is live, and EGL reads the terminated attribute list synchronously.
        unsafe {
            let image = (self.create_image)(
                display,
                ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                ptr::null_mut(),
                attrs.as_ptr(),
            );
            if image.is_null() {
                return None;
            }
            let texture = gl.create_texture().ok();
            let texture = texture.and_then(|tex| {
                let previous = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                (self.bind_image)(glow::TEXTURE_2D, image);
                gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, 0);
                let error = gl.get_error();
                gl.bind_texture(glow::TEXTURE_2D, previous);
                if error == glow::NO_ERROR {
                    Some(tex)
                } else {
                    gl.delete_texture(tex);
                    None
                }
            });
            // An EGLImage's GL sibling keeps the storage alive after the image is destroyed.
            (self.destroy_image)(display, image);
            texture
        }
    }
}

fn byte_addressed_modifier(modifier: u64) -> bool {
    modifier == 0 || (INTEL_X_TILED..=INTEL_YF_TILED).contains(&modifier)
}

struct ImportedTextures {
    device: wgpu::Device,
    raw: [glow::NativeTexture; 2],
    // The DMA-BUF itself keeps the memory allocated, but only this reference stops the
    // FFmpeg surface pool from reusing it while the compositor is still sampling it.
    _surface: Arc<dyn DmaBufFrame>,
}

impl Drop for ImportedTextures {
    fn drop(&mut self) {
        // SAFETY: The texture owns a clone of the device from which both names were created.
        let Some(hal_device) = (unsafe { self.device.as_hal::<Gles>() }) else {
            return;
        };
        let gl = hal_device.context().lock();
        // SAFETY: Both HAL textures have retired and the correct EGL context is current.
        unsafe {
            for name in self.raw {
                gl.delete_texture(name);
            }
        }
    }
}
