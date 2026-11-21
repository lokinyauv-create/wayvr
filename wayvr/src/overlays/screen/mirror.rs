use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use glam::{Affine2, Affine3A, Quat, Vec2, Vec3, vec3};
use wlx_common::astr_containers::AStrMapExt;
use wlx_capture::{WlxCapture, pipewire::ScreenCastParams};
use wlx_common::{
    overlays::{BackendAttrib, BackendAttribValue},
    windowing::OverlayWindowState,
};

use crate::{
    backend::input::{HoverResult, PointerHit},
    config::none_if_0,
    overlays::screen::{
        backend::CaptureType,
        capture::{WlxCaptureIn, WlxCaptureOut},
        pw::ScreenCastBackend,
    },
    state::AppState,
    subsystem::hid::WheelDelta,
    windowing::{
        backend::{FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender},
        window::{OverlayCategory, OverlayWindowConfig},
    },
};

use super::backend::ScreenBackend;
static MIRROR_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// `input` is true when the position of the picked source on the desktop is known (a monitor):
/// then the pointer and the wheel are passed to the desktop like on a normal screen overlay
pub struct MirrorBackend(ScreenBackend, bool);

impl OverlayBackend for MirrorBackend {
    fn init(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        Ok(())
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        self.0.should_render(app)
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        self.0.render(app, rdr)?;
        Ok(())
    }
    fn pause(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.0.pause(app)
    }
    fn resume(&mut self, app: &mut AppState) -> anyhow::Result<()> {
        self.0.resume(app)
    }

    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.0.frame_meta()
    }

    fn notify(&mut self, app: &mut AppState, event_data: OverlayEventData) -> anyhow::Result<()> {
        self.0.notify(app, event_data)
    }

    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        if self.1 {
            self.0.on_hover(app, hit)
        } else {
            HoverResult::consume()
        }
    }
    fn on_left(&mut self, app: &mut AppState, hand: usize) {
        if self.1 {
            self.0.on_left(app, hand);
        }
    }
    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        if pressed {
            crate::overlays::keyboard::request_chat_off();
        }
        if self.1 {
            self.0.on_pointer(app, hit, pressed);
        }
    }
    fn on_scroll(&mut self, app: &mut AppState, hit: &PointerHit, delta: WheelDelta) {
        if self.1 {
            self.0.on_scroll(app, hit, delta);
        }
    }
    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        self.0.get_interaction_transform()
    }
    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        self.0.get_attrib(attrib)
    }
    fn set_attrib(&mut self, app: &mut AppState, value: BackendAttribValue) -> bool {
        self.0.set_attrib(app, value)
    }
}

fn mirrors_file() -> std::path::PathBuf {
    wlx_common::config_io::get_config_root().join("mirrors.json")
}

/// Names of the mirrors that were open when WayVR was closed
pub fn saved_mirrors() -> Vec<Arc<str>> {
    let names: Vec<String> = std::fs::read_to_string(mirrors_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    // the next new mirror must not reuse a saved name
    let max = names
        .iter()
        .filter_map(|n| n.strip_prefix("M-").and_then(|x| x.parse::<usize>().ok()))
        .max()
        .unwrap_or(0);
    MIRROR_COUNTER.fetch_max(max + 1, Ordering::Relaxed);
    names.into_iter().map(Into::into).collect()
}

fn write_saved(names: &[String]) {
    if let Ok(t) = serde_json::to_string(names) {
        let _ = std::fs::write(mirrors_file(), t);
    }
}

fn remember_mirror(name: &str) {
    let mut names: Vec<String> = saved_mirrors().iter().map(|n| n.to_string()).collect();
    if !names.iter().any(|n| n == name) {
        names.push(name.to_string());
        write_saved(&names);
    }
}

/// A mirror was closed: forget it and its portal token
pub fn forget_mirror(name: &str, app: &mut AppState) {
    let names: Vec<String> = saved_mirrors()
        .iter()
        .map(|n| n.to_string())
        .filter(|n| n != name)
        .collect();
    write_saved(&names);
    if app.session.pw_tokens.arc_rm(name).is_some() {
        let _ = crate::state::save_pw_token_config(app.session.pw_tokens.clone());
    }
}

pub fn new_mirror_name() -> Arc<str> {
    format!("M-{}", MIRROR_COUNTER.fetch_add(1, Ordering::Relaxed)).into()
}

pub fn new_mirror(name: Arc<str>, app: &mut AppState) -> anyhow::Result<OverlayWindowConfig> {
    fn finalize_fn(
        name: Arc<str>,
        pos: Vec2,
        size: Vec2,
        capture: Box<dyn WlxCapture<WlxCaptureIn, WlxCaptureOut>>,
        app: &mut AppState,
    ) -> Box<dyn OverlayBackend> {
        let mut renderer =
            ScreenBackend::new_raw(name, app.feats.xr_backend, CaptureType::PipeWire, capture);

        // the portal tells where a monitor is on the desktop; a window has no known position
        let known = size.x > 0.0 && size.y > 0.0;
        if known {
            renderer.logical_pos = pos;
            renderer.logical_size = size;
            renderer.apply_mouse_transform_with_override(wlx_capture::frame::Transform::Undefined);
        }

        Box::new(MirrorBackend(renderer, known))
    }

    remember_mirror(&name);
    let token = app.session.pw_tokens.arc_get(&name).map(|t| t.clone().into());
    let params = ScreenCastParams {
        token,
        embed_mouse: true,
        screens_only: false,
        persist: true,
        allow_multiple: false,
    };

    let backend = ScreenCastBackend::new_raw(
        name.clone(),
        "".into(),
        Vec2::ZERO,
        Vec2::ZERO,
        params,
        app,
        finalize_fn,
    )?;

    Ok(OverlayWindowConfig {
        name,
        category: OverlayCategory::Mirror,
        show_on_spawn: true,
        default_state: OverlayWindowState {
            positioning: wlx_common::windowing::Positioning::Floating,
            curvature: none_if_0(app.session.config.default_curvature),
            alpha: app.session.config.default_opacity,
            interactable: true,
            grabbable: true,
            // same as a monitor: in front of the face, then stays put
            transform: Affine3A::from_scale_rotation_translation(
                Vec3::ONE * 1.5 * app.session.config.default_overlay_scale,
                Quat::IDENTITY,
                vec3(0.0, 0.0, -1.4),
            ),
            ..OverlayWindowState::default()
        },
        ..OverlayWindowConfig::from_backend(Box::new(backend))
    })
}
