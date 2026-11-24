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
use glam::{Affine3A, EulerRot, Mat3, Mat4, Quat, Vec3, Vec4};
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
        input::HandInputs,
        swapchain::{SwapchainOpts, WlxSwapchain, create_swapchain},
        tracker_feed::TrackerFeed,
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

/// Which input drives a moving part
#[derive(Clone, Copy)]
enum Src {
    Trigger,
    Squeeze,
    A,
    B,
    System,
}

/// How a part of the model moves (read from the SteamVR model's .json), all in the model's own frame
#[derive(Clone)]
enum Anim {
    Fixed,
    /// turns around `pivot` by `deg` degrees at full value
    Rotate { pivot: Vec3, axis: Vec3, deg: f32, src: Src },
    /// slides along `axis` by `dist` meters at full value
    Slide { axis: Vec3, dist: f32, src: Src },
    /// thumbstick: tilts around `center` in the frame `frame`, `tilt` degrees at the edge
    Stick { center: Vec3, frame: Quat, tilt: f32, press: Vec3 },
    /// finger dot of the trackpad: shown while touched, moves with the finger
    Pad { frame: Quat, tx: f32, ty: f32 },
}

impl Anim {
    fn value(src: Src, inp: &HandInputs) -> f32 {
        match src {
            Src::Trigger => inp.trigger,
            Src::Squeeze => inp.squeeze,
            Src::A => f32::from(inp.a),
            Src::B => f32::from(inp.b),
            Src::System => f32::from(inp.system),
        }
    }

    /// Transform of the part inside the model; `None` = hidden
    fn local(&self, inp: &HandInputs) -> Option<Mat4> {
        Some(match self {
            Self::Fixed => Mat4::IDENTITY,
            Self::Rotate { pivot, axis, deg, src } => {
                let v = Self::value(*src, inp).clamp(0.0, 1.0);
                Mat4::from_translation(*pivot)
                    * Mat4::from_axis_angle(axis.normalize_or_zero(), (deg * v).to_radians())
                    * Mat4::from_translation(-*pivot)
            }
            Self::Slide { axis, dist, src } => {
                let v = Self::value(*src, inp).clamp(0.0, 1.0);
                Mat4::from_translation(axis.normalize_or_zero() * (*dist * v))
            }
            Self::Stick { center, frame, tilt, press } => {
                let x = inp.stick[0].clamp(-1.0, 1.0);
                let y = inp.stick[1].clamp(-1.0, 1.0);
                // the frame's Y runs back along the top face, X to the right, Z into the body
                let tilt_q = Quat::from_rotation_y((-tilt * x).to_radians())
                    * Quat::from_rotation_x((-tilt * y).to_radians());
                let rot = *frame * tilt_q * frame.inverse();
                let push = if inp.stick_click { *press * 1.5 } else { Vec3::ZERO };
                Mat4::from_translation(*center + push)
                    * Mat4::from_quat(rot)
                    * Mat4::from_translation(-*center)
            }
            Self::Pad { frame, tx, ty } => {
                if !inp.pad_touch {
                    return None;
                }
                let d = *frame * Vec3::new(inp.pad[0].clamp(-1.0, 1.0) * tx, 0.0, -inp.pad[1].clamp(-1.0, 1.0) * ty);
                Mat4::from_translation(d)
            }
        })
    }
}

struct HandGpu {
    verts: Subbuffer<[MeshVertex]>,
    indices: Subbuffer<[u32]>,
    index_count: u32,
    texture_set: Arc<DescriptorSet>,
    color: [f32; 4],
    anim: Anim,
}

/// One controller: parts (a user model has one fixed part) and the offset of the model from the pose
struct Hand {
    base: Mat4,
    parts: Vec<HandGpu>,
}

struct LoadedModel {
    id: String,
    hands: [Option<Hand>; 2],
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

    /// VIVE tracker models at the calibrated tracker positions (shown while the program's dots are on)
    feed: TrackerFeed,
    tracker_mesh: Option<HandGpu>,
    tracker_failed: bool,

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
            feed: TrackerFeed::new(),
            tracker_mesh: None,
            tracker_failed: false,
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

    fn texture_set(&self, app: &AppState, mesh: &MeshData) -> anyhow::Result<Arc<DescriptorSet>> {
        let view = if let Some(t) = &mesh.texture {
            let mut cmd = app.gfx.create_xfer_command_buffer(CommandBufferUsage::OneTimeSubmit)?;
            let img = cmd.upload_image(t.width, t.height, Format::R8G8B8A8_SRGB, &t.rgba)?;
            cmd.build_and_execute_now()?;
            ImageView::new_default(img)?
        } else {
            self.white.clone()
        };
        Ok(DescriptorSet::new(
            app.gfx.descriptor_set_allocator.clone(),
            self.layout.set_layouts()[0].clone(),
            [WriteDescriptorSet::image_view_sampler(0, view, self.sampler.clone())],
            [],
        )?)
    }

    fn upload(&self, app: &AppState, mesh: &MeshData) -> anyhow::Result<HandGpu> {
        let set = self.texture_set(app, mesh)?;
        self.upload_with(app, mesh, set, Anim::Fixed)
    }

    fn upload_with(
        &self,
        app: &AppState,
        mesh: &MeshData,
        set: Arc<DescriptorSet>,
        anim: Anim,
    ) -> anyhow::Result<HandGpu> {
        let verts = app
            .gfx
            .new_buffer(BufferUsage::VERTEX_BUFFER, mesh.verts.iter())?;
        let indices = app
            .gfx
            .new_buffer(BufferUsage::INDEX_BUFFER, mesh.indices.iter())?;

        Ok(HandGpu {
            verts,
            indices,
            index_count: mesh.indices.len() as u32,
            texture_set: set,
            color: mesh.color,
            anim,
        })
    }

    /// The Index controller assembled from SteamVR's separate parts, so the trigger, grip,
    /// stick, trackpad and buttons can move like in SteamVR
    fn load_index_hand(&self, app: &AppState, dir: &std::path::Path, side: &str) -> anyhow::Result<Hand> {
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(
            dir.join(format!("valve_controller_knu_1_0_{side}.json")),
        )?)?;
        let comps = &json["components"];
        let texture = format!("valve_controller_knu_1_0_{side}_diff.png");

        // (component, file) of the parts that are drawn
        let parts = [
            ("body", "body.obj"),
            ("trackpad", "trackpad.obj"),
            ("trigger", "trigger.obj"),
            ("squeeze", "gripsqueeze.obj"),
            ("thumbstick", "thumbstick.obj"),
            ("button_a", "button_a.obj"),
            ("button_b", "button_b.obj"),
            ("sys_button", "button_system.obj"),
            ("trackpad_touch", "trackpad_touch.obj"),
        ];
        let mut set: Option<Arc<DescriptorSet>> = None;
        let mut out = Vec::new();
        for (name, file) in parts {
            let spec = HandSpec {
                model: file.to_string(),
                texture: if set.is_none() { Some(texture.clone()) } else { None },
                scale: 1.0,
                position: [0.0; 3],
                rotation: [0.0; 3],
                color: None,
            };
            let mesh = controller_mesh::load_hand(dir, &spec, false)?;
            let shared = match &set {
                Some(s) => s.clone(),
                None => {
                    let s = self.texture_set(app, &mesh)?;
                    set = Some(s.clone());
                    s
                }
            };
            let anim = parse_anim(&comps[name]);
            out.push(self.upload_with(app, &mesh, shared, anim)?);
        }
        Ok(Hand {
            // Same as xrizer (what VRChat uses): the SteamVR model frame is the OpenXR grip pose
            // moved by the inverse of the Knuckles "raw pose" offset
            base: {
                let _ = INDEX_OFFSET_POSITION;
                let (rx, ry, rz) = if side == "left" {
                    (15.392f32, -2.071f32, 0.303f32)
                } else {
                    (15.392, 2.071, -0.303)
                };
                Mat4::from_rotation_translation(
                    Quat::from_euler(EulerRot::XYZ, rx.to_radians(), ry.to_radians(), rz.to_radians()),
                    Vec3::new(0.0, -0.015, 0.13),
                )
                .inverse()
            },
            parts: out,
        })
    }

    fn load_model(&self, app: &AppState, entry: &ModelEntry) -> anyhow::Result<LoadedModel> {
        let mut hands: [Option<Hand>; 2] = [None, None];
        let mut use_aim = false;

        if entry.id == BUILTIN_INDEX_ID && entry.dir.is_none() {
            let (left, right) = models::find_steamvr_index_dirs().context("SteamVR Index models not found")?;
            for (i, (dir, side)) in [(left, "left"), (right, "right")].into_iter().enumerate() {
                hands[i] = Some(self.load_index_hand(app, &dir, side)?);
            }
        } else {
            let dir = entry.dir.as_ref().context("model folder")?;
            let manifest = models::read_manifest(dir).context("manifest.json")?;
            use_aim = manifest.pose.as_deref() == Some("aim");
            for (i, spec) in [&manifest.left, &manifest.right].into_iter().enumerate() {
                if let Some(spec) = spec {
                    let mesh = controller_mesh::load_hand(dir, spec, false)?;
                    hands[i] = Some(Hand { base: Mat4::IDENTITY, parts: vec![self.upload(app, &mesh)?] });
                }
            }
            if manifest.mirror_left_from_right
                && hands[0].is_none()
                && let Some(spec) = &manifest.right
            {
                let mesh = controller_mesh::load_hand(dir, spec, true)?;
                hands[0] = Some(Hand { base: Mat4::IDENTITY, parts: vec![self.upload(app, &mesh)?] });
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

    /// Poses of the trackers to draw (WayVR space); empty unless the calibrator's dots are switched on
    fn tracker_poses(&mut self, app: &AppState, xr: &XrState) -> Vec<Affine3A> {
        let dots = crate::gui::panel::trackers::status().is_some_and(|s| s.dots);
        if !dots {
            // the room grid wants the real tracker positions even when the models are not drawn
            let lead_ns = if xr.instance.exts().khr_convert_timespec_time.is_some() {
                xr.instance
                    .now()
                    .map_or(12_000_000, |now| xr.predicted_display_time.as_nanos() - now.as_nanos())
            } else {
                12_000_000
            };
            let poses = self.feed.poll(&app.input_state.hmd, lead_ns);
            wlx_common::room::set_tracker_points(poses.iter().map(|p| p.translation).collect());
            return Vec::new();
        }
        if self.tracker_mesh.is_none() {
            if self.tracker_failed {
                return Vec::new();
            }
            match self.load_tracker_mesh(app) {
                Ok(m) => self.tracker_mesh = Some(m),
                Err(e) => {
                    log::error!("Tracker model: {e:#}");
                    self.tracker_failed = true;
                    return Vec::new();
                }
            }
        }
        // how far ahead of now the frame is shown (the headset pose is for that moment)
        let lead_ns = if xr.instance.exts().khr_convert_timespec_time.is_some() {
            xr.instance
                .now()
                .map_or(12_000_000, |now| xr.predicted_display_time.as_nanos() - now.as_nanos())
        } else {
            12_000_000
        };
        let poses = self.feed.poll(&app.input_state.hmd, lead_ns);
        wlx_common::room::set_tracker_points(poses.iter().map(|p| p.translation).collect());
        poses
    }

    /// `~/.config/wayvr/trackers/vive-tracker/model.obj` + `model.png` (SteamVR's generic_tracker, in meters)
    fn load_tracker_mesh(&self, app: &AppState) -> anyhow::Result<HandGpu> {
        let dir = wlx_common::config_io::get_config_root().join("trackers").join("vive-tracker");
        let spec = HandSpec {
            model: "model.obj".into(),
            texture: Some("model.png".into()),
            scale: 1.0,
            position: [0.0; 3],
            rotation: [0.0; 3],
            color: None,
        };
        let mesh = controller_mesh::load_hand(&dir, &spec, false)
            .with_context(|| format!("model in {}", dir.display()))?;
        log::info!("Tracker model loaded from {}", dir.display());
        self.upload(app, &mesh)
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
        inputs: &[HandInputs; 2],
        show_hands: bool,
        futures: &mut GpuFutures,
    ) {
        self.drawn = false;
        if self.broken || views.len() < 2 {
            return;
        }
        self.poll_selection();
        let hands = show_hands && self.selection.enabled;
        let trackers = self.tracker_poses(app, xr);
        if !hands && trackers.is_empty() {
            return;
        }

        if hands && self.model.as_ref().map(|m| &m.id) != self.resolve_entry().as_ref().map(|e| &e.id) {
            self.model = None;
        }
        let mut hands = hands;
        if hands && self.model.is_none() {
            match self.resolve_entry() {
                Some(entry) if self.failed.as_ref() != Some(&entry.id) => match self.load_model(app, &entry) {
                    Ok(m) => self.model = Some(m),
                    Err(e) => {
                        log::error!("Controller model '{}': {e:#}", entry.id);
                        self.failed = Some(entry.id);
                        hands = false;
                    }
                },
                _ => hands = false,
            }
        }
        if !hands && trackers.is_empty() {
            return;
        }

        if let Err(e) = self.render_inner(app, xr, views, grip_poses, inputs, hands, &trackers, futures) {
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
        inputs: &[HandInputs; 2],
        hands: bool,
        trackers: &[Affine3A],
        futures: &mut GpuFutures,
    ) -> anyhow::Result<()> {
        let poses: [Option<Affine3A>; 2] = match self.model.as_ref().filter(|_| hands) {
            Some(model) => std::array::from_fn(|i| {
                if model.use_aim {
                    let p = &app.input_state.pointers[i];
                    p.tracked.then_some(p.raw_pose)
                } else {
                    grip_poses[i]
                }
            }),
            None => [None, None],
        };
        if poses.iter().all(Option::is_none) && trackers.is_empty() {
            return Ok(());
        }

        self.ensure_target(xr, app)?;
        let model = self.model.as_ref().filter(|_| hands);
        let tracker_mesh = if trackers.is_empty() { None } else { self.tracker_mesh.as_ref() };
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

                if let (Some(mesh), true) = (tracker_mesh, !trackers.is_empty()) {
                    for pose in trackers {
                        let world = Mat4::from(*pose);
                        let mvp = proj * view_m * world;
                        let r = Mat3::from_mat4(world);
                        let push = Push {
                            mvp: mvp.to_cols_array_2d(),
                            rot0: Vec4::from((r.x_axis, 0.0)).to_array(),
                            rot1: Vec4::from((r.y_axis, 0.0)).to_array(),
                            rot2: Vec4::from((r.z_axis, 0.0)).to_array(),
                            color: mesh.color,
                        };
                        cmd.command_buffer
                            .bind_descriptor_sets(
                                PipelineBindPoint::Graphics,
                                self.layout.clone(),
                                0,
                                vec![mesh.texture_set.clone()],
                            )?
                            .push_constants(self.layout.clone(), 0, push)?
                            .bind_vertex_buffers(0, mesh.verts.clone())?
                            .bind_index_buffer(mesh.indices.clone())?
                            .draw_indexed(mesh.index_count, 1, 0, 0, 0)?;
                    }
                }

                let no_hands: [Option<Hand>; 2] = [None, None];
                let hand_list = model.map_or(&no_hands, |m| &m.hands);
                for ((hand, pose), inp) in hand_list.iter().zip(poses.iter()).zip(inputs.iter()) {
                    let (Some(hand), Some(pose)) = (hand, pose) else {
                        continue;
                    };
                    for part in &hand.parts {
                        let Some(local) = part.anim.local(inp) else {
                            continue;
                        };
                        let world = Mat4::from(*pose) * hand.base * local;
                        let mvp = proj * view_m * world;
                        let r = Mat3::from_mat4(world);
                        let push = Push {
                            mvp: mvp.to_cols_array_2d(),
                            rot0: Vec4::from((r.x_axis, 0.0)).to_array(),
                            rot1: Vec4::from((r.y_axis, 0.0)).to_array(),
                            rot2: Vec4::from((r.z_axis, 0.0)).to_array(),
                            color: part.color,
                        };
                        cmd.command_buffer
                            .bind_descriptor_sets(
                                PipelineBindPoint::Graphics,
                                self.layout.clone(),
                                0,
                                vec![part.texture_set.clone()],
                            )?
                            .push_constants(self.layout.clone(), 0, push)?
                            .bind_vertex_buffers(0, part.verts.clone())?
                            .bind_index_buffer(part.indices.clone())?
                            .draw_indexed(part.index_count, 1, 0, 0, 0)?;
                    }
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

fn v3(v: &serde_json::Value) -> Vec3 {
    let f = |i: usize| v[i].as_f64().unwrap_or(0.0) as f32;
    Vec3::new(f(0), f(1), f(2))
}

fn euler(v: &serde_json::Value) -> Quat {
    let r = v3(v);
    Quat::from_euler(EulerRot::ZYX, r.z.to_radians(), r.y.to_radians(), r.x.to_radians())
}

fn src_of(path: &str) -> Option<Src> {
    Some(match path {
        "/input/trigger" => Src::Trigger,
        "/input/grip" => Src::Squeeze,
        "/input/a/click" => Src::A,
        "/input/b/click" => Src::B,
        "/input/system/click" => Src::System,
        _ => return None,
    })
}

/// Reads the `motion` of a component of SteamVR's render model description
fn parse_anim(comp: &serde_json::Value) -> Anim {
    let m = &comp["motion"];
    let end = |k: &str| m["value_mapping"][1].as_f64().unwrap_or(0.0) as f32 * if k.is_empty() { 1.0 } else { 1.0 };
    match m["type"].as_str() {
        Some("rotate") => {
            let path = m["trigger_path"].as_str().unwrap_or("");
            match src_of(path) {
                Some(src) => Anim::Rotate { pivot: v3(&m["pivot"]), axis: v3(&m["axis"]), deg: end(""), src },
                None => Anim::Fixed, // the trackpad scroll wheel is not drawn
            }
        }
        Some("translate") => {
            let path = m["pressed_path"].as_str().or(m["component_path"].as_str()).unwrap_or("");
            match src_of(path) {
                // grip: the file says -18 (about 1 mm in all); buttons give meters
                Some(Src::Squeeze) => Anim::Slide { axis: v3(&m["axis"]), dist: end("") * 0.00006, src: Src::Squeeze },
                Some(src) => Anim::Slide { axis: v3(&m["axis"]), dist: end(""), src },
                None => Anim::Fixed,
            }
        }
        Some("joystick") => Anim::Stick {
            center: v3(&m["center"]),
            frame: euler(&comp["component_local"]["rotate_xyz"]),
            tilt: m["joystick_rotation_x"][0].as_f64().unwrap_or(18.0) as f32,
            press: v3(&m["press_translate"]) * 1.0,
        },
        Some("trackpad") if m["center"].is_array() => Anim::Pad {
            frame: euler(&m["rotate_xyz"]),
            tx: m["touch_translate_x"][1].as_f64().unwrap_or(0.009) as f32,
            ty: m["touch_translate_y"][0].as_f64().unwrap_or(0.015) as f32,
        },
        _ => Anim::Fixed,
    }
}
