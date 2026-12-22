//! The people of a frame, bent into the shape they dance in now.

use glam::Mat4;

use crate::crowd::{Ground, Prepared};
use crate::frame::Frame;
use crate::pass_profile::PassQueries;

use super::Renderer;

impl Renderer {
    /// Nothing without a crowd.
    pub(super) fn prepare_crowd(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        view_proj: Mat4,
        height: u32,
        cones: usize,
        pass_queries: &mut PassQueries,
    ) -> Option<Prepared> {
        let ground = Ground::under(&frame.crowd);
        let sent = self.bounce.crowd(&self.gpu.queue, ground);
        if frame.crowd.is_empty() {
            return None;
        }
        encoder.clear_buffer(&sent, 0, None);
        let plan = crate::crowd::plan(
            luma_crowd::library::Library::shipped(),
            &frame.crowd,
            &frame.camera,
            view_proj,
            height,
        );
        let storage = wgpu::BufferUsages::STORAGE;
        let uniform = wgpu::BufferUsages::UNIFORM;
        let people = self.storage(encoder, &plan.people, storage, "crowd-people");
        let count = [plan.people.len() as u32, 0, 0, 0];
        let count = self.storage(encoder, &count, uniform, "crowd-count");
        let params = crate::crowd::LightParams::new(plan.people.len(), cones, ground);
        let params = self.storage(encoder, &[params], uniform, "crowd-light-params");
        Some(self.gpu.crowd().prepare(
            &self.gpu.device,
            encoder,
            &mut self.crowd,
            [&people, &count, &params, &sent],
            plan,
            &frame.crowd,
            pass_queries.compute("crowd-pose", None),
        ))
    }
}
