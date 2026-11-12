//! Draws 3D models of the controllers (Valve Index by default, or a user model) over the real
//! controllers while WayVR shows its screens. They go into one OpenXR projection layer
//! (stereo, with its own depth buffer) that is submitted together with the other layers.
//!
//! Models and format: `wlx_common::controller_models`, `controllers/README.md`. Created with Claude (AI).

use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context;
use glam::{Affine3A, Mat4, Vec4};
use openxr as xr;
use smallvec::smallvec;
use vulkano::{
    buffer::{BufferContents, BufferUsage, Subbuffer},
    command_buffer::{CommandBufferUsage, RenderingAttachmentInfo, RenderingInfo},
    descriptor_set::{DescriptorSet, WriteDescriptorSet},
    format::{ClearValue, Format},
    image::{
        Image, ImageCreateInfo, ImageType, ImageUsage,
        sampler::{Filter, Sampler, SamplerAddressMode, SamplerCreateInfo},
        view::ImageView,
    },
    memory::allocator::AllocationCreateInfo,
    pipeline::{
        DynamicState, GraphicsPipeline, Pipeline, PipelineBindPoint, PipelineLayout,
        PipelineShaderStageCreateInfo,
        graphics::{
            GraphicsPipelineCreateInfo,
            color_blend::{ColorBlendAttachmentState, ColorBlendState},
            depth_stencil::{DepthState, DepthStencilState},
            input_assembly::InputAssemblyState,
            multisample::MultisampleState,
            rasterization::{CullMode, RasterizationState},
            subpass::PipelineRenderingCreateInfo,
            vertex_input::{Vertex, VertexDefinition},
            viewport::{Scissor, Viewport, ViewportState},
        },
        layout::PipelineDescriptorSetLayoutCreateInfo,
    },
    render_pass::{AttachmentLoadOp, AttachmentStoreOp},
};
use wlx_common::controller_models::{
    self as models, BUILTIN_INDEX_ID, HandSpec, INDEX_OFFSET_POSITION, ModelEntry, Selection,
};

use crate::{
    backend::openxr::{
        controller_mesh::{self, MeshData, MeshVertex},
        helpers::posef_to_transform,
        swapchain::{SwapchainOpts, WlxSwapchain, create_swapchain},
        XrState,
    },
    graphics::GpuFutures,
    state::AppState,
};

mod vs {
    vulkano_shaders::shader! {
        ty: "vertex",
        src: r"
            #version 450
            layout(location = 0) in vec3 pos;
            layout(location = 1) in vec3 normal;
            layout(location = 2) in vec2 uv;
            layout(push_constant) uniform Push {
                mat4 mvp;
                vec4 rot0;
                vec4 rot1;
                vec4 rot2;
                vec4 color;
            } pc;
            layout(location = 0) out vec3 v_normal;
            layout(location = 1) out vec2 v_uv;
            void main() {
                gl_Position = pc.mvp * vec4(pos, 1.0);
                v_normal = normal.x * pc.rot0.xyz + normal.y * pc.rot1.xyz + normal.z * pc.rot2.xyz;
                v_uv = uv;
            }
        ",
    }
}

mod fs {
    vulkano_shaders::shader! {
        ty: "fragment",
        src: r"
            #version 450
            layout(location = 0) in vec3 v_normal;
            layout(location = 1) in vec2 v_uv;
            layout(set = 0, binding = 0) uniform sampler2D tex;
            layout(push_constant) uniform Push {
                mat4 mvp;
                vec4 rot0;
                vec4 rot1;
                vec4 rot2;
                vec4 color;
            } pc;
            layout(location = 0) out vec4 out_color;
            void main() {
                vec3 n = normalize(v_normal);
                vec3 sun = normalize(vec3(0.35, 0.85, 0.4));
                float light = 0.42 + 0.58 * clamp(abs(dot(n, sun)) * 0.5 + 0.5 * max(dot(n, sun), 0.0), 0.0, 1.0);
                vec4 t = texture(tex, v_uv);
                // premultiplied colour: the layer is blended with the scene by its alpha
                float a = t.a * pc.color.a;
                out_color = vec4(t.rgb * pc.color.rgb * light * a, a);
            }
        ",
    }
}

#[repr(C)]
#[derive(BufferContents, Clone, Copy)]
struct Push {
    mvp: [[f32; 4]; 4],
    rot0: [f32; 4],
    rot1: [f32; 4],
    rot2: [f32; 4],
    color: [f32; 4],
}

const DEPTH_FORMAT: Format = Format::D32_SFLOAT;
const NEAR: f32 = 0.03;
const FAR: f32 = 20.0;

struct HandGpu {
    verts: Subbuffer<[MeshVertex]>,
    indices: Subbuffer<[u32]>,
    index_count: u32,
    texture_set: Arc<DescriptorSet>,
    color: [f32; 4],
}

struct LoadedModel {
    id: String,
    hands: [Option<HandGpu>; 2],
    use_aim: bool,
}

pub(super) struct ControllerRenderer {
    pipeline: Arc<GraphicsPipeline>,
    layout: Arc<PipelineLayout>,
    sampler: Arc<Sampler>,
    white: Arc<ImageView>,

    selection: Selection,
    selection_mtime: Option<SystemTime>,
    next_check: Instant,
    model: Option<LoadedModel>,
    /// a model that failed to load is not tried again until the choice changes
    failed: Option<String>,

    extent: [u32; 2],
    swapchain: Option<WlxSwapchain>,
    depth: Option<Arc<ImageView>>,
    drawn: bool,
    drawn_once: bool,
    broken: bool,
}

impl ControllerRenderer {
    pub(super) fn new(app: &AppState, extent: [u32; 2]) -> anyhow::Result<Self> {
        models::install_example_if_missing();

        let device = app.gfx.device.clone();
        let vs = vs::load(device.clone())?.entry_point("main").context("vs entry")?;
        let fs = fs::load(device.clone())?.entry_point("main").context("fs entry")?;
        let vertex_input = MeshVertex::per_vertex().definition(&vs)?;
        let stages = smallvec![
            PipelineShaderStageCreateInfo::new(vs),
            PipelineShaderStageCreateInfo::new(fs)
        ];
        let layout = vulkano::pipeline::PipelineLayout::new(
            device.clone(),
            PipelineDescriptorSetLayoutCreateInfo::from_stages(&stages)
                .into_pipeline_layout_create_info(device.clone())?,
        )?;

        let pipeline = GraphicsPipeline::new(
            device.clone(),
            None,
            GraphicsPipelineCreateInfo {
                stages,
                vertex_input_state: Some(vertex_input),
                input_assembly_state: Some(InputAssemblyState::default()),
                viewport_state: Some(ViewportState::default()),
                rasterization_state: Some(RasterizationState {
                    cull_mode: CullMode::None,
                    ..Default::default()
                }),
                multisample_state: Some(MultisampleState::default()),
                depth_stencil_state: Some(DepthStencilState {
                    depth: Some(DepthState::simple()),
                    ..Default::default()
                }),
                color_blend_state: Some(ColorBlendState::with_attachment_states(
                    1,
                    ColorBlendAttachmentState::default(),
                )),
                dynamic_state: [DynamicState::Viewport, DynamicState::Scissor]
                    .into_iter()
                    .collect(),
                subpass: Some(
                    PipelineRenderingCreateInfo {
                        color_attachment_formats: vec![Some(app.gfx.surface_format)],
                        depth_attachment_format: Some(DEPTH_FORMAT),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..GraphicsPipelineCreateInfo::layout(layout.clone())
            },
        )?;

        let sampler = Sampler::new(
            device,
            SamplerCreateInfo {
                mag_filter: Filter::Linear,
                min_filter: Filter::Linear,
                address_mode: [SamplerAddressMode::Repeat; 3],
                ..Default::default()
            },
        )?;

        let mut cmd = app.gfx.create_xfer_command_buffer(CommandBufferUsage::OneTimeSubmit)?;
        let white = cmd.upload_image(1, 1, Format::R8G8B8A8_SRGB, &[255, 255, 255, 255])?;
        cmd.build_and_execute_now()?;

        Ok(Self {
            pipeline,
            layout,
            sampler,
            white: ImageView::new_default(white)?,
            selection: models::load_selection(),
            selection_mtime: models::selection_mtime(),
            next_check: Instant::now() + Duration::from_secs(1),
            model: None,
            failed: None,
            extent,
            swapchain: None,
            depth: None,
            drawn: false,
            drawn_once: false,
            broken: false,
        })
    }

    /// Re-reads the choice made in the settings tab (checked once per second)
    fn poll_selection(&mut self) {
        if Instant::now() < self.next_check {
            return;
        }
        self.next_check = Instant::now() + Duration::from_secs(1);
        let mtime = models::selection_mtime();
        if mtime != self.selection_mtime {
            self.selection_mtime = mtime;
            self.selection = models::load_selection();
            self.failed = None;
            log::info!(
                "Controller models: enabled={} model={}",
                self.selection.enabled,
                self.selection.model
            );
        }
    }

    fn resolve_entry(&self) -> Option<ModelEntry> {
        let list = models::list_models();
        list.iter()
            .find(|e| e.id == self.selection.model)
            .or_else(|| list.first())
            .cloned()
    }

    fn upload(&self, app: &AppState, mesh: &MeshData) -> anyhow::Result<HandGpu> {
        let verts = app
            .gfx
            .new_buffer(BufferUsage::VERTEX_BUFFER, mesh.verts.iter())?;
        let indices = app
            .gfx
            .new_buffer(BufferUsage::INDEX_BUFFER, mesh.indices.iter())?;

        let view = if let Some(t) = &mesh.texture {
            let mut cmd = app.gfx.create_xfer_command_buffer(CommandBufferUsage::OneTimeSubmit)?;
            let img = cmd.upload_image(t.width, t.height, Format::R8G8B8A8_SRGB, &t.rgba)?;
            cmd.build_and_execute_now()?;
            ImageView::new_default(img)?
        } else {
            self.white.clone()
        };
        let set = DescriptorSet::new(
            app.gfx.descriptor_set_allocator.clone(),
            self.layout.set_layouts()[0].clone(),
            [WriteDescriptorSet::image_view_sampler(
                0,
                view,
                self.sampler.clone(),
            )],
            [],
        )?;
        Ok(HandGpu {
            verts,
            indices,
            index_count: mesh.indices.len() as u32,
            texture_set: set,
            color: mesh.color,
        })
    }

    fn load_model(&self, app: &AppState, entry: &ModelEntry) -> anyhow::Result<LoadedModel> {
        let mut hands: [Option<HandGpu>; 2] = [None, None];
        let mut use_aim = false;

        if entry.id == BUILTIN_INDEX_ID && entry.dir.is_none() {
            let (left, right) = models::find_steamvr_index_dirs().context("SteamVR Index models not found")?;
            for (i, (dir, side)) in [(left, "left"), (right, "right")].into_iter().enumerate() {
                let spec = HandSpec {
                    model: format!("valve_controller_knu_1_0_{side}.obj"),
                    texture: Some(format!("valve_controller_knu_1_0_{side}_diff.png")),
                    scale: 1.0,
                    position: INDEX_OFFSET_POSITION,
                    rotation: [0.0; 3],
                    color: None,
                };
                let mesh = controller_mesh::load_hand(&dir, &spec, false)?;
                hands[i] = Some(self.upload(app, &mesh)?);
            }
        } else {
            let dir = entry.dir.as_ref().context("model folder")?;
            let manifest = models::read_manifest(dir).context("manifest.json")?;
            use_aim = manifest.pose.as_deref() == Some("aim");
            for (i, spec) in [&manifest.left, &manifest.right].into_iter().enumerate() {
                if let Some(spec) = spec {
                    let mesh = controller_mesh::load_hand(dir, spec, false)?;
                    hands[i] = Some(self.upload(app, &mesh)?);
                }
            }
            if manifest.mirror_left_from_right
                && hands[0].is_none()
                && let Some(spec) = &manifest.right
            {
                let mesh = controller_mesh::load_hand(dir, spec, true)?;
                hands[0] = Some(self.upload(app, &mesh)?);
            }
        }
        if hands.iter().all(Option::is_none) {
            anyhow::bail!("the model has no hands");
        }
        log::info!("Controller model '{}' loaded", entry.id);
        Ok(LoadedModel {
            id: entry.id.clone(),
            hands,
            use_aim,
        })
    }

    fn ensure_target(&mut self, xr: &XrState, app: &AppState) -> anyhow::Result<()> {
        if self.swapchain.is_none() {
            self.swapchain = Some(create_swapchain(
                xr,
                app.gfx.clone(),
                self.extent,
                2,
                SwapchainOpts::new(),
            )?);
        }
        if self.depth.is_none() {
            let img = Image::new(
                app.gfx.memory_allocator.clone(),
                ImageCreateInfo {
                    image_type: ImageType::Dim2d,
                    format: DEPTH_FORMAT,
                    extent: [self.extent[0], self.extent[1], 1],
                    usage: ImageUsage::DEPTH_STENCIL_ATTACHMENT,
                    ..Default::default()
                },
                AllocationCreateInfo::default(),
            )?;
            self.depth = Some(ImageView::new_default(img)?);
        }
        Ok(())
    }

    /// Draws both controllers into the stereo swapchain (does nothing when there is nothing to draw)
    pub(super) fn render(
        &mut self,
        app: &AppState,
        xr: &XrState,
        views: &[xr::View],
        grip_poses: &[Option<Affine3A>; 2],
        futures: &mut GpuFutures,
    ) {
        self.drawn = false;
        if self.broken || views.len() < 2 {
            return;
        }
        self.poll_selection();
        if !self.selection.enabled {
            return;
        }

        if self.model.as_ref().map(|m| &m.id) != self.resolve_entry().as_ref().map(|e| &e.id) {
            self.model = None;
        }
        if self.model.is_none() {
            let Some(entry) = self.resolve_entry() else {
                return;
            };
            if self.failed.as_ref() == Some(&entry.id) {
                return;
            }
            match self.load_model(app, &entry) {
                Ok(m) => self.model = Some(m),
                Err(e) => {
                    log::error!("Controller model '{}': {e:#}", entry.id);
                    self.failed = Some(entry.id);
                    return;
                }
            }
        }

        if let Err(e) = self.render_inner(app, xr, views, grip_poses, futures) {
            log::error!("Controller models are switched off: {e:#}");
            self.broken = true;
            if let Some(sc) = self.swapchain.as_mut() {
                let _ = sc.ensure_image_released();
            }
        }
    }

    fn render_inner(
        &mut self,
        app: &AppState,
        xr: &XrState,
        views: &[xr::View],
        grip_poses: &[Option<Affine3A>; 2],
        futures: &mut GpuFutures,
    ) -> anyhow::Result<()> {
        let model = self.model.as_ref().context("no model")?;
        let poses: [Option<Affine3A>; 2] = std::array::from_fn(|i| {
            if model.use_aim {
                let p = &app.input_state.pointers[i];
                p.tracked.then_some(p.raw_pose)
            } else {
                grip_poses[i]
            }
        });
        if poses.iter().all(Option::is_none) {
            return Ok(());
        }

        self.ensure_target(xr, app)?;
        let model = self.model.as_ref().context("no model")?;
        let swapchain = self.swapchain.as_mut().context("swapchain")?;
        let depth = self.depth.clone().context("depth")?;
        let wsi = swapchain.acquire_wait_image()?;

        let mut cmd = app
            .gfx
            .create_gfx_command_buffer(CommandBufferUsage::OneTimeSubmit)?;
        let [w, h] = self.extent;

        for eye in 0..2 {
            let view = &views[eye];
            let view_m = Mat4::from(posef_to_transform(&view.pose)).inverse();
            let proj = projection(&view.fov);

            cmd.command_buffer.begin_rendering(RenderingInfo {
                color_attachments: vec![Some(RenderingAttachmentInfo {
                    load_op: AttachmentLoadOp::Clear,
                    store_op: AttachmentStoreOp::Store,
                    clear_value: Some(ClearValue::Float([0.0; 4])),
                    ..RenderingAttachmentInfo::image_view(wsi.views[eye].clone())
                })],
                depth_attachment: Some(RenderingAttachmentInfo {
                    load_op: AttachmentLoadOp::Clear,
                    store_op: AttachmentStoreOp::DontCare,
                    clear_value: Some(ClearValue::Depth(1.0)),
                    ..RenderingAttachmentInfo::image_view(depth.clone())
                }),
                ..Default::default()
            })?;

            unsafe {
                cmd.command_buffer
                    .set_viewport(
                        0,
                        smallvec![Viewport {
                            offset: [0.0, 0.0],
                            extent: [w as f32, h as f32],
                            depth_range: 0.0..=1.0,
                        }],
                    )?
                    .set_scissor(
                        0,
                        smallvec![Scissor {
                            offset: [0, 0],
                            extent: [w, h],
                        }],
                    )?
                    .bind_pipeline_graphics(self.pipeline.clone())?;

                for (hand, pose) in model.hands.iter().zip(poses.iter()) {
                    let (Some(hand), Some(pose)) = (hand, pose) else {
                        continue;
                    };
                    let mvp = proj * view_m * Mat4::from(*pose);
                    let r = pose.matrix3;
                    let push = Push {
                        mvp: mvp.to_cols_array_2d(),
                        rot0: Vec4::from((r.x_axis, 0.0)).to_array(),
                        rot1: Vec4::from((r.y_axis, 0.0)).to_array(),
                        rot2: Vec4::from((r.z_axis, 0.0)).to_array(),
                        color: hand.color,
                    };
                    cmd.command_buffer
                        .bind_descriptor_sets(
                            PipelineBindPoint::Graphics,
                            self.layout.clone(),
                            0,
                            vec![hand.texture_set.clone()],
                        )?
                        .push_constants(self.layout.clone(), 0, push)?
                        .bind_vertex_buffers(0, hand.verts.clone())?
                        .bind_index_buffer(hand.indices.clone())?
                        .draw_indexed(hand.index_count, 1, 0, 0, 0)?;
                }
            }
            cmd.command_buffer.end_rendering()?;
        }

        futures.execute(cmd.queue.clone(), cmd.build()?)?;
        if !self.drawn_once {
            self.drawn_once = true;
            log::info!(
                "Controller models: first frame drawn (left {}, right {}, {}x{} per eye)",
                if poses[0].is_some() { "tracked" } else { "no pose" },
                if poses[1].is_some() { "tracked" } else { "no pose" },
                w,
                h
            );
        }
        self.drawn = true;
        Ok(())
    }

    /// Hands the swapchain image back to the runtime (must come after the GPU work is done)
    pub(super) fn release(&mut self) -> anyhow::Result<()> {
        if let Some(sc) = self.swapchain.as_mut() {
            sc.ensure_image_released()?;
        }
        Ok(())
    }

    /// The two eye views of the layer, or `None` when nothing was drawn this frame
    pub(super) fn layer_views<'a>(
        &'a self,
        views: &[xr::View],
    ) -> Option<[xr::CompositionLayerProjectionView<'a, xr::Vulkan>; 2]> {
        if !self.drawn || views.len() < 2 {
            return None;
        }
        let sc = self.swapchain.as_ref()?;
        Some(std::array::from_fn(|i| {
            xr::CompositionLayerProjectionView::new()
                .pose(views[i].pose)
                .fov(views[i].fov)
                .sub_image(sc.get_subimage(i as u32))
        }))
    }
}

/// Vulkan projection (depth 0..1, y down) from an OpenXR field of view
fn projection(fov: &xr::Fovf) -> Mat4 {
    let l = fov.angle_left.tan();
    let r = fov.angle_right.tan();
    let u = fov.angle_up.tan();
    let d = fov.angle_down.tan();
    let a = FAR / (NEAR - FAR);
    let b = NEAR * FAR / (NEAR - FAR);
    Mat4::from_cols(
        Vec4::new(2.0 / (r - l), 0.0, 0.0, 0.0),
        Vec4::new(0.0, -2.0 / (u - d), 0.0, 0.0),
        Vec4::new((r + l) / (r - l), -(u + d) / (u - d), a, -1.0),
        Vec4::new(0.0, 0.0, b, 0.0),
    )
}
