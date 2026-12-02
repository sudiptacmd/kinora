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
        Self {
            renderer: VideoRenderer::new(device, queue, format),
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
