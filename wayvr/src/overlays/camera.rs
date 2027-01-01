//! The real room through the front cameras of the headset: comes up by itself near a drawn wall, or when she asks
//! («Кімната» → «Ще» → «Глянути»).
//!
//! The picture is a flat window in front of the head, put where the head WAS when the picture was taken: so the
//! room stands still although the picture is a little late. Each eye gets its own camera under OpenXR; SteamVR
//! gets one picture for both eyes.
//! Created with Claude (AI).

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use glam::{Affine2, Affine3A, Vec3, Vec3A};
use vulkano::{command_buffer::CommandBufferUsage, format::Format, image::view::ImageView, image::sampler::Filter};
use wgui::gfx::{
    cmd::WGfxClearMode,
    pipeline::{WGfxPipeline, WPipelineCreateInfo},
};
use wlx_common::{
    headset_camera::{Camera, load},
    overlays::{BackendAttrib, BackendAttribValue, StereoMode},
    room::{self, RoomKind, item_enabled},
    room_frame,
    windowing::{OverlayWindowState, Positioning},
};

use crate::{
    backend::input::{HoverResult, PointerHit},
    graphics::Vert2Uv,
    state::AppState,
    subsystem::{
        headset_camera::{self as source, Frame},
        hid::WheelDelta,
    },
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        manager::OverlayWindowManager,
        window::{OverlayCategory, OverlayWindowConfig},
    },
};

pub const CAMERA_NAME: &str = "headset-camera";
/// how far the window is; the things of the real room at this distance are seen exactly in their places
const AWAY: f32 = 1.3;
/// width and height of the window, metres
const SIZE: f32 = 2.8;
const EXTENT: u32 = 1024;
/// the game stays a little visible through the picture
const STRONGEST: f32 = 0.92;
/// head / hand to a wall: the picture starts to come at the first distance and is full at half of it
const HEAD_M: f32 = 0.7;
const HAND_M: f32 = 0.25;
/// the camera itself is switched on earlier: it needs a second or two to wake up
const WARM_UP_M: f32 = 0.9;
/// the head pose given for a frame is the expected one, for about this long ahead
const AHEAD: Duration = Duration::from_millis(25);

static PEEK: AtomicBool = AtomicBool::new(false);

pub fn peeking() -> bool {
    PEEK.load(Relaxed)
}

pub fn set_peek(on: bool) {
    PEEK.store(on, Relaxed);
}

struct Shared {
    /// where the head was lately
    poses: VecDeque<(Instant, Affine3A)>,
    fade: f32,
    last: Instant,
    frame: Option<Frame>,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

/// where the head was at this moment, between the two nearest known poses
fn pose_at(poses: &VecDeque<(Instant, Affine3A)>, at: Instant) -> Option<Affine3A> {
    let i = poses.iter().position(|p| p.0 >= at).unwrap_or(poses.len().checked_sub(1)?);
    let (t1, b) = poses[i];
    let Some((t0, a)) = i.checked_sub(1).map(|j| poses[j]) else { return Some(b) };
    let span = (t1 - t0).as_secs_f32();
    let k = if span > 0.0 { (at.saturating_duration_since(t0).as_secs_f32() / span).clamp(0.0, 1.0) } else { 1.0 };
    let q = glam::Quat::from_mat3a(&a.matrix3).slerp(glam::Quat::from_mat3a(&b.matrix3), k);
    Some(Affine3A::from_rotation_translation(q, a.translation.lerp(b.translation, k).into()))
}

/// how strongly the picture is wanted (0..1) and whether the camera has to be on
fn need(app: &AppState) -> (f32, bool) {
    let d = room::snapshot();
    if peeking() {
        return (1.0, true);
    }
    // (at the desk and in bed the wall is always near)
    if !d.camera || wlx_common::room_things::rest().is_some() || !d.show_all || super::room::is_drawing() {
        return (0.0, false);
    }
    let to_room = room_frame::view().inverse();
    let head = to_room.transform_point3a(app.input_state.hmd.translation);
    let hands: Vec<Vec3A> = app.input_state.pointers.iter().filter(|p| p.tracked).map(|p| to_room.transform_point3a(p.raw_pose.translation)).collect();
    let (mut best, mut on) = (0.0f32, false);
    for i in d.items.iter().filter(|i| i.kind == RoomKind::Wall && item_enabled(i, &d.folders)) {
        let a = room::nearest(i, &[head]);
        let b = if hands.is_empty() { f32::INFINITY } else { room::nearest(i, &hands) };
        let ramp = |d: f32, from: f32| ((from - d) / (from * 0.5)).clamp(0.0, 1.0);
        best = best.max(ramp(a, HEAD_M)).max(ramp(b, HAND_M));
        on |= a < WARM_UP_M || b < HAND_M * 2.0;
    }
    (best, on)
}

/// Every frame, before the windows are drawn
pub fn update<T: Default>(mgr: &mut OverlayWindowManager<T>, app: &mut AppState) {
    let (want, on) = need(app);
    source::want(on);
    let now = Instant::now();
    let mut guard = SHARED.lock().unwrap();
    let s = guard.get_or_insert_with(|| Shared { poses: VecDeque::new(), fade: 0.0, last: now, frame: None });
    s.poses.push_back((now + AHEAD, app.input_state.hmd));
    while s.poses.len() > 60 {
        s.poses.pop_front();
    }
    let frame = if on || s.fade > 0.0 { source::latest() } else { None };
    if peeking() && frame.is_none() && source::problem().is_some() {
        set_peek(false);
        super::room_menu::note("Камера шолома не відповідає.");
    }
    // comes in a quarter of a second, goes in half a second; without a picture nothing is shown
    let dt = (now - s.last).as_secs_f32().min(0.1);
    s.last = now;
    let target = if frame.is_some() { want } else { 0.0 };
    s.fade = if target > s.fade { (s.fade + dt * 4.0).min(target) } else { (s.fade - dt * 2.0).max(target) };
    let fresh = frame.as_ref().map(|f| f.number) != s.frame.as_ref().map(|f| f.number);
    // (the last picture is kept while it fades away)
    if frame.is_some() || s.fade <= 0.0 {
        s.frame = frame;
    }

    let Some(o) = mgr.lookup(CAMERA_NAME).and_then(|id| mgr.mut_by_id(id)) else { return };
    let show = s.fade > 0.0 && s.frame.is_some();
    if !show {
        if o.config.is_active() {
            o.config.deactivate();
        }
        return;
    }
    let appears = !o.config.is_active();
    if appears {
        o.config.activate(app, false);
    }
    if let (true, Some(f)) = (fresh || appears, s.frame.as_ref())
        && let Some(head) = pose_at(&s.poses, f.at)
        && let Some(st) = o.config.active_state.as_mut()
    {
        st.transform = head * Affine3A::from_scale_rotation_translation(Vec3::splat(SIZE), glam::Quat::IDENTITY, Vec3::new(0.0, 0.0, -AWAY));
        o.config.dirty = true;
    }
}

/// what the shader needs to know about a camera
fn params(c: &Camera, index: usize, fade: f32, multiplied: bool) -> Vec<f32> {
    let m = c.from_head;
    let v = |a: Vec3A| [a.x, a.y, a.z, 0.0];
    let half = SIZE * 0.5;
    [
        v(m.transform_vector3a(Vec3A::X * SIZE)),
        v(m.transform_vector3a(Vec3A::NEG_Y * SIZE)),
        v(m.transform_point3a(Vec3A::new(-half, half, -AWAY))),
        [c.focal[0], c.focal[1], c.center[0], c.center[1]],
        c.k,
        [index as f32 * c.size[0], fade, f32::from(u8::from(multiplied)), 0.0],
    ]
    .concat()
}

struct CameraBackend {
    pipeline: Option<Arc<WGfxPipeline<Vert2Uv>>>,
    cameras: Option<[Camera; 2]>,
    image: Option<(u64, Arc<ImageView>)>,
    meta: FrameMeta,
}

impl OverlayBackend for CameraBackend {
    fn init(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        let shaders = &app.gfx_extras.shaders;
        self.pipeline = Some(app.gfx.create_pipeline(
            shaders.get("vert_quad").unwrap(),  // want panic
            shaders.get("frag_camera").unwrap(), // want panic
            WPipelineCreateInfo::new(app.gfx.surface_format),
        )?);
        Ok(())
    }
    fn pause(&mut self, _: &mut AppState) -> anyhow::Result<()> {
        self.image = None;
        Ok(())
    }
    fn resume(&mut self, _: &mut AppState) -> anyhow::Result<()> {
        Ok(())
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        let Some(frame) = SHARED.lock().unwrap().as_ref().and_then(|s| s.frame.clone()) else { return Ok(ShouldRender::Unable) };
        if self.image.as_ref().is_none_or(|i| i.0 != frame.number) {
            let mut x = app.gfx.create_xfer_command_buffer(CommandBufferUsage::OneTimeSubmit)?;
            let image = x.upload_image((source::WIDTH / 2) as _, source::HEIGHT as _, Format::R8G8B8A8_UNORM, &frame.yuyv)?;
            x.build_and_execute_now()?;
            self.image = Some((frame.number, ImageView::new_default(image)?));
        }
        // (every frame: the fade changes too)
        Ok(ShouldRender::Should)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        let (Some(pipeline), Some(cameras), Some((_, image))) = (&self.pipeline, &self.cameras, &self.image) else { return Ok(()) };
        let fade = SHARED.lock().unwrap().as_ref().map_or(0.0, |s| s.fade) * STRONGEST;
        for (eye, cmd) in rdr.cmd_bufs.iter_mut().enumerate() {
            let pass = pipeline.create_pass(
                [EXTENT as f32; 2],
                [0.0, 0.0],
                app.gfx_extras.quad_verts.clone(),
                0..4,
                0..1,
                vec![
                    pipeline.uniform_sampler(0, image.clone(), Filter::Nearest)?,
                    pipeline.uniform_buffer_upload(1, params(&cameras[eye.min(1)], eye.min(1), fade, app.feats.xr_backend.is_open_xr()))?,
                ],
                &Default::default(),
            )?;
            cmd.run_ref(&pass)?;
        }
        Ok(())
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        Some(self.meta)
    }
    fn notify(&mut self, _: &mut AppState, _: OverlayEventData) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_hover(&mut self, _: &mut AppState, _: &PointerHit) -> HoverResult {
        HoverResult::default()
    }
    fn on_left(&mut self, _: &mut AppState, _: usize) {}
    fn on_pointer(&mut self, _: &mut AppState, _: &PointerHit, _: bool) {}
    fn on_scroll(&mut self, _: &mut AppState, _: &PointerHit, _: WheelDelta) {}
    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        None
    }
    fn get_attrib(&self, _: BackendAttrib) -> Option<BackendAttribValue> {
        None
    }
    fn set_attrib(&mut self, _: &mut AppState, _: BackendAttribValue) -> bool {
        false
    }
}

/// None = this headset has no known cameras
pub fn create_camera(app: &AppState) -> Option<OverlayWindowConfig> {
    let cameras = load().inspect_err(|e| log::info!("camera: {e:#}")).ok()?;
    let backend = CameraBackend {
        pipeline: None,
        cameras: Some(cameras),
        image: None,
        meta: FrameMeta {
            extent: [EXTENT; 2],
            format: app.gfx.surface_format,
            clear: WGfxClearMode::Clear([0.0; 4]),
            stereo: if app.feats.xr_backend.is_open_xr() { StereoMode::LeftRight } else { StereoMode::None },
            ..Default::default()
        },
    };
    Some(OverlayWindowConfig {
        name: CAMERA_NAME.into(),
        category: OverlayCategory::Internal,
        global: true,
        default_state: OverlayWindowState { interactable: false, grabbable: false, positioning: Positioning::Static, ..OverlayWindowState::default() },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_is_found_in_the_past() {
        let t = Instant::now();
        let at = |ms: u64, x: f32| (t + Duration::from_millis(ms), Affine3A::from_translation(Vec3::new(x, 0.0, 0.0)));
        let p: VecDeque<_> = [at(0, 0.0), at(10, 1.0), at(20, 2.0)].into();
        let x = |ms| pose_at(&p, t + Duration::from_millis(ms)).unwrap().translation.x;
        assert!((x(5) - 0.5).abs() < 1e-3 && (x(15) - 1.5).abs() < 1e-3);
        assert!((x(50) - 2.0).abs() < 1e-3 && x(0).abs() < 1e-3);
        assert!(pose_at(&VecDeque::new(), t).is_none());
    }
}
