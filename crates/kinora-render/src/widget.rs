//! Glue for iced's `shader` widget.
//!
//! ```ignore
//! iced::widget::shader(VideoProgram::new(frame_arc, serial, Scaling::Bicubic))
//!     .width(Fill).height(Fill)
//! ```
//! `serial` must change whenever `frame` is replaced; the GPU upload only happens when it does,
//! so redraws that do not carry a new frame (UI animation while paused) cost no upload.

use std::sync::Arc;

use iced::Rectangle;
use iced::mouse;
use iced::widget::shader::{self, Viewport};
use kinora_core::VideoFrame;

use crate::{Scaling, VideoRenderer};

/// iced shader `Program` that shows one decoded frame.
#[derive(Debug, Clone)]
pub struct VideoProgram {
    pub frame: Option<Arc<VideoFrame>>,
    pub serial: u64,
    pub scaling: Scaling,
    /// Corner radius (logical px) of the video viewport; > 0 for rounded PiP windows.
    pub corner_radius: f32,
}

impl VideoProgram {
    pub fn with_corner_radius(mut self, r: f32) -> Self {
        self.corner_radius = r;
        self
    }

    pub fn new(frame: Option<Arc<VideoFrame>>, serial: u64, scaling: Scaling) -> Self {
        Self {
            frame,
            serial,
            scaling,
            corner_radius: 0.0,
        }
    }
}

impl<Message> shader::Program<Message> for VideoProgram {
    type State = ();
    type Primitive = VideoPrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        _bounds: Rectangle,
    ) -> VideoPrimitive {
        VideoPrimitive {
            frame: self.frame.clone(),
            serial: self.serial,
            scaling: self.scaling,
            corner_radius: self.corner_radius,
        }
    }
}

/// Per-draw primitive (cheap: one `Arc` clone).
#[derive(Debug)]
pub struct VideoPrimitive {
    frame: Option<Arc<VideoFrame>>,
    serial: u64,
    scaling: Scaling,
    corner_radius: f32,
}

/// Shared GPU state stored in iced's pipeline storage.
#[derive(Debug)]
pub struct VideoPipeline {
    renderer: VideoRenderer,
    uploaded: Option<u64>,
    prepared: bool,
}

impl shader::Pipeline for VideoPipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let mut renderer = VideoRenderer::new(device, queue, format);
        renderer.prepare_pipeline(false, false);
        Self {
            renderer,
            uploaded: None,
            prepared: false,
        }
    }

    fn trim(&mut self) {
        // Iced retains the pipeline when its widget goes away. Release the plane
        // textures when the window paints Home, Photos, or another view without video.
        if !std::mem::take(&mut self.prepared) {
            self.renderer.clear_frame();
            self.uploaded = None;
        }
    }
}

impl shader::Primitive for VideoPrimitive {
    type Pipeline = VideoPipeline;

    fn prepare(
        &self,
        pipeline: &mut VideoPipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let Some(frame) = &self.frame else {
            pipeline.renderer.set_visible(false);
            pipeline.uploaded = None;
            return;
        };
        pipeline.prepared = true;
        if pipeline.uploaded != Some(self.serial) {
            match pipeline.renderer.upload(device, queue, frame) {
                Ok(()) => pipeline.uploaded = Some(self.serial),
                // Keep showing the previous frame; do not retry this serial every redraw.
                Err(_) => pipeline.uploaded = Some(self.serial),
            }
        }
        let scale = viewport.scale_factor();
        pipeline.renderer.prepare(
            queue,
            (bounds.width, bounds.height),
            (bounds.width * scale, bounds.height * scale),
            self.scaling,
            self.corner_radius * scale,
        );
    }

    fn draw(&self, pipeline: &VideoPipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        pipeline.renderer.draw(render_pass);
        true
    }
}

// ---- multi-surface: N camera tiles --------------------------------------------------------
//
// iced keeps one pipeline per primitive type, so `VideoPipeline` can hold exactly one frame.
// Camera tiles use their own primitive whose pipeline owns one `VideoRenderer` slot per tile
// id. A slot is created on first use (a few hundred microseconds), re-uploaded only when its
// serial changes, and dropped when a frame passes without the tile being drawn.

/// iced shader `Program` for one camera tile. `id` is any stable per-tile key.
#[derive(Debug, Clone)]
pub struct TileProgram {
    pub id: u32,
    pub frame: Option<Arc<VideoFrame>>,
    pub serial: u64,
    /// Corner radius in logical px.
    pub corner_radius: f32,
    /// Horizontal mirror (self view).
    pub mirror: bool,
}

impl<Message> shader::Program<Message> for TileProgram {
    type State = ();
    type Primitive = TilePrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: mouse::Cursor,
        _bounds: Rectangle,
    ) -> TilePrimitive {
        TilePrimitive {
            id: self.id,
            frame: self.frame.clone(),
            serial: self.serial,
            corner_radius: self.corner_radius,
            mirror: self.mirror,
        }
    }
}

#[derive(Debug)]
pub struct TilePrimitive {
    id: u32,
    frame: Option<Arc<VideoFrame>>,
    serial: u64,
    corner_radius: f32,
    mirror: bool,
}

#[derive(Debug)]
struct TileSlot {
    renderer: VideoRenderer,
    uploaded: Option<u64>,
    used: bool,
}

/// One renderer per tile id.
#[derive(Debug)]
pub struct TilePipeline {
    format: wgpu::TextureFormat,
    slots: std::collections::HashMap<u32, TileSlot>,
}

impl shader::Pipeline for TilePipeline {
    fn new(_device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        Self {
            format,
            slots: std::collections::HashMap::new(),
        }
    }

    fn trim(&mut self) {
        // A tile that was not prepared since the last trim is gone (hidden, camera off, left).
        self.slots.retain(|_, slot| std::mem::take(&mut slot.used));
    }
}

impl shader::Primitive for TilePrimitive {
    type Pipeline = TilePipeline;

    fn prepare(
        &self,
        pipeline: &mut TilePipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        let Some(frame) = &self.frame else {
            if let Some(slot) = pipeline.slots.get_mut(&self.id) {
                slot.used = true;
                slot.renderer.set_visible(false);
            }
            return;
        };
        let (format, id) = (pipeline.format, self.id);
        let slot = pipeline.slots.entry(id).or_insert_with(|| TileSlot {
            renderer: VideoRenderer::new(device, queue, format),
            uploaded: None,
            used: true,
        });
        slot.used = true;
        if slot.uploaded != Some(self.serial) {
            // On error keep showing the previous frame and do not retry this serial.
            let _ = slot.renderer.upload(device, queue, frame);
            slot.uploaded = Some(self.serial);
        }
        let scale = viewport.scale_factor();
        slot.renderer.prepare_mirrored(
            queue,
            (bounds.width, bounds.height),
            (bounds.width * scale, bounds.height * scale),
            Scaling::Linear,
            self.corner_radius * scale,
            self.mirror,
        );
    }

    fn draw(&self, pipeline: &TilePipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        pipeline
            .slots
            .get(&self.id)
            .is_some_and(|slot| slot.renderer.draw(render_pass))
    }
}
