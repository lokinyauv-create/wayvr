use std::{
    sync::{Arc, LazyLock, atomic::AtomicU64},
    time::Instant,
};

use glam::{Affine2, DVec2, Vec2, vec2};
use wlx_capture::{WlxCapture, frame::Transform};

use crate::{
    XrBackend,
    backend::input::{HoverResult, PointerHit, PointerMode},
    overlays::screen::capture::MyFirstDmaExporter,
    state::AppState,
    subsystem::{
        hid::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, WheelDelta},
        input::InputFocus,
    },
    windowing::backend::{
        FrameMeta, OverlayBackend, OverlayEventData, RenderResources, ShouldRender, ui_transform,
    },
};
use wlx_common::{
    config::CaptureMethod,
    overlays::{BackendAttrib, BackendAttribValue, MouseTransform, StereoMode},
};

use super::capture::{ScreenPipeline, WlxCaptureIn, WlxCaptureOut, receive_callback};

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static NEXT_MOVE: AtomicU64 = AtomicU64::new(0);

fn now_millis() -> u64 {
    START.elapsed().as_millis() as u64
}

fn can_move() -> bool {
    now_millis() > NEXT_MOVE.load(std::sync::atomic::Ordering::Relaxed)
}

fn set_next_move(millis_from_now: u64) {
    NEXT_MOVE.store(
        now_millis() + millis_from_now,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// Where the last press went and how long the click freeze keeps the mouse there
struct LastClick {
    pos: Vec2,
    freeze_until: u64,
}

static LAST_CLICK: std::sync::Mutex<Option<LastClick>> = std::sync::Mutex::new(None);

/// How far a shaky hand may be off on the second press of a double click (part of the width)
const DOUBLE_CLICK_SLOP: f32 = 0.03;

/// The spot a press goes to: a quick second press next to the first one stays on it, otherwise the
/// desktop would not see a double click. Anything else is clicked exactly where it was aimed.
fn click_spot(
    last: &mut Option<LastClick>,
    now: u64,
    freeze_millis: u64,
    aimed: Vec2,
    slop: f32,
) -> Vec2 {
    let pos = match last {
        Some(l) if now <= l.freeze_until && l.pos.distance(aimed) <= slop => l.pos,
        _ => aimed,
    };
    *last = Some(LastClick {
        pos,
        freeze_until: now + freeze_millis,
    });
    pos
}

pub(super) enum CaptureType {
    PipeWire,
    ScreenCopy,
    Xshm,
}

/// Mouse button each pointer holds down on a monitor right now
static HELD_BTN: std::sync::Mutex<[Option<u16>; 4]> = std::sync::Mutex::new([None; 4]);

pub struct ScreenBackend {
    name: Arc<str>,
    capture_type: CaptureType,
    capture: Box<dyn WlxCapture<WlxCaptureIn, WlxCaptureOut>>,
    pipeline: Option<ScreenPipeline>,
    cur_frame: Option<WlxCaptureOut>,
    meta: Option<FrameMeta>,
    mouse_transform: Affine2,
    interaction_transform: Option<Affine2>,
    stereo: Option<StereoMode>,
    stereo_full_frame: bool,
    stereo_adjust_mouse: bool,
    pub(super) logical_pos: Vec2,
    pub(super) logical_size: Vec2,
    mouse_transform_override: MouseTransform,
    just_resumed: bool,
}

impl ScreenBackend {
    pub(super) fn new_raw(
        name: Arc<str>,
        xr_backend: XrBackend,
        capture_type: CaptureType,
        capture: Box<dyn WlxCapture<WlxCaptureIn, WlxCaptureOut>>,
    ) -> Self {
        Self {
            name,
            capture_type,
            capture,
            pipeline: None,
            cur_frame: None,
            meta: None,
            mouse_transform: Affine2::ZERO,
            interaction_transform: None,
            stereo: xr_backend.is_open_xr().then_some(StereoMode::None),
            stereo_full_frame: false,
            stereo_adjust_mouse: false,
            logical_pos: Vec2::ZERO,
            logical_size: Vec2::ZERO,
            mouse_transform_override: MouseTransform::Default,
            just_resumed: false,
        }
    }

    pub(super) fn apply_mouse_transform_with_override(&mut self, transform: Transform) {
        let mut size = self.logical_size;
        let pos = self.logical_pos;

        if self.stereo_adjust_mouse
            && let Some(stereo) = self.stereo.as_ref()
        {
            match stereo {
                StereoMode::LeftRight | StereoMode::RightLeft => size.x *= 0.5,
                StereoMode::TopBottom | StereoMode::BottomTop => size.y *= 0.5,
                _ => {}
            }
        }

        self.mouse_transform = match transform {
            Transform::Normal | Transform::Undefined => {
                Affine2::from_cols(vec2(size.x, 0.), vec2(0., size.y), pos)
            }
            Transform::Rotated90 => Affine2::from_cols(
                vec2(0., size.y),
                vec2(-size.x, 0.),
                vec2(pos.x + size.x, pos.y),
            ),
            Transform::Rotated180 => Affine2::from_cols(
                vec2(-size.x, 0.),
                vec2(0., -size.y),
                vec2(pos.x + size.x, pos.y + size.y),
            ),
            Transform::Rotated270 => Affine2::from_cols(
                vec2(0., -size.y),
                vec2(size.x, 0.),
                vec2(pos.x, pos.y + size.y),
            ),
            Transform::Flipped => Affine2::from_cols(
                vec2(-size.x, 0.),
                vec2(0., size.y),
                vec2(pos.x + size.x, pos.y),
            ),
            Transform::Flipped90 => {
                Affine2::from_cols(vec2(0., size.y), vec2(size.x, 0.), vec2(pos.x, pos.y))
            }
            Transform::Flipped180 => Affine2::from_cols(
                vec2(size.x, 0.),
                vec2(0., -size.y),
                vec2(pos.x, pos.y + size.y),
            ),
            Transform::Flipped270 => Affine2::from_cols(
                vec2(0., -size.y),
                vec2(-size.x, 0.),
                vec2(pos.x + size.x, pos.y + size.y),
            ),
        };
    }
}

impl OverlayBackend for ScreenBackend {
    fn init(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        Ok(())
    }
    fn should_render(&mut self, app: &mut AppState) -> anyhow::Result<ShouldRender> {
        if !self.capture.is_ready() {
            let supports_dmabuf = app
                .gfx
                .device
                .enabled_extensions()
                .ext_external_memory_dma_buf
                && self.capture.supports_dmbuf();

            let capture_method = app.session.config.capture_method;

            let allow_dmabuf = !matches!(
                capture_method,
                CaptureMethod::PipeWireCpu | CaptureMethod::ScreenCopyCpu
            );

            let (dmabuf_formats, dma_exporter) = if !supports_dmabuf {
                log::info!("Capture method does not support DMA-buf");
                if app.gfx_extras.queue_capture.is_none() {
                    log::warn!(
                        "Current GPU does not support multiple queues. Software capture will take place on the main thread. Expect degraded performance."
                    );
                }
                ([].as_slice(), None)
            } else if !allow_dmabuf {
                log::info!(
                    "Not using DMA-buf capture due to {}",
                    capture_method.as_ref()
                );
                if app.gfx_extras.queue_capture.is_none() {
                    log::warn!(
                        "Current GPU does not support multiple queues. Software capture will take place on the main thread. Expect degraded performance."
                    );
                }
                ([].as_slice(), None)
            } else {
                log::warn!(
                    "Using GPU capture. If you're having issues with screens, go to the Dashboard's Settings tab and switch 'Wayland capture method' to a CPU option!"
                );

                let dma_exporter = if matches!(self.capture_type, CaptureType::ScreenCopy) {
                    Some(MyFirstDmaExporter::new(
                        app.gfx.clone(),
                        app.gfx_extras.drm_formats.clone(),
                    ))
                } else {
                    None
                };

                (&*app.gfx_extras.drm_formats, dma_exporter)
            };

            let user_data = WlxCaptureIn::new(self.name.clone(), app, dma_exporter);
            self.capture
                .init(dmabuf_formats, user_data, receive_callback);
            self.capture.request_new_frame();
            return Ok(ShouldRender::Unable);
        }

        if let Some(frame) = self.capture.receive() {
            let stereo = self.stereo.unwrap_or(StereoMode::None);
            let mut meta = frame.get_frame_meta(&app.session.config, stereo);

            if let Some(stereo) = self.stereo {
                // Apply stereo full frame logic
                if self.stereo_full_frame {
                    match stereo {
                        StereoMode::LeftRight | StereoMode::RightLeft => {
                            meta.extent[0] /= 2;
                        }
                        StereoMode::TopBottom | StereoMode::BottomTop => {
                            meta.extent[1] /= 2;
                        }
                        _ => {}
                    }
                }
            }

            if let Some(pipeline) = self.pipeline.as_mut() {
                if self.meta.is_some_and(|old| old.extent != meta.extent)
                    || frame.format.transform != pipeline.transform()
                {
                    pipeline.set_layout(
                        app,
                        [meta.extent[0] as _, meta.extent[1] as _],
                        [0., 0.],
                        frame.format.transform,
                    )?;
                    self.interaction_transform = Some(ui_transform(meta.extent));
                }
            } else {
                let pipeline =
                    ScreenPipeline::new(&meta, app, stereo, [0., 0.], frame.format.transform)?;
                self.pipeline = Some(pipeline);
                self.interaction_transform = Some(ui_transform(meta.extent));
            }

            self.meta = Some(meta);
            self.cur_frame = Some(frame);

            Ok(ShouldRender::Should)
        } else if self.cur_frame.is_some() {
            if self.just_resumed {
                self.just_resumed = false;
                Ok(ShouldRender::Should)
            } else {
                Ok(ShouldRender::Can)
            }
        } else {
            log::trace!("{}: backend ready, but no image received.", self.name);
            Ok(ShouldRender::Unable)
        }
    }
    fn render(&mut self, app: &mut AppState, rdr: &mut RenderResources) -> anyhow::Result<()> {
        // want panic; must be some if should_render was not Unable
        let capture = self.cur_frame.as_ref().unwrap();
        let image = capture.image.clone();

        // want panic; must be Some if cur_frame is also Some
        self.pipeline
            .as_mut()
            .unwrap()
            .render(image, capture.mouse.as_ref(), app, rdr)?;
        self.capture.request_new_frame();
        Ok(())
    }
    fn pause(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        self.capture.pause();
        Ok(())
    }
    fn resume(&mut self, _app: &mut AppState) -> anyhow::Result<()> {
        self.just_resumed = true;
        self.capture.resume();
        Ok(())
    }
    fn frame_meta(&mut self) -> Option<FrameMeta> {
        self.meta
    }

    fn notify(&mut self, _app: &mut AppState, _event_data: OverlayEventData) -> anyhow::Result<()> {
        Ok(())
    }

    fn on_hover(&mut self, app: &mut AppState, hit: &PointerHit) -> HoverResult {
        #[cfg(debug_assertions)]
        log::trace!("Hover: {:?}", hit.uv);

        let pick_now = app.input_state.picking_focus.is_picking();
        if pick_now {
            app.input_state.stop_picking();
            app.hid_provider
                .set_input_focus(app.wvr_server.as_mut(), InputFocus::PhysicalScreen);
        }

        if can_move()
            && (!app.session.config.focus_follows_mouse_mode
                || app.input_state.pointers[hit.pointer].now.move_mouse)
        {
            let pos = self.mouse_transform.transform_point2(hit.uv);
            app.hid_provider
                .inner
                .mouse_move(DVec2::new(pos.x as _, pos.y as _));
            set_next_move(app.session.config.mouse_move_interval_ms as _);
        }
        HoverResult::consume()
    }
    fn on_pointer(&mut self, app: &mut AppState, hit: &PointerHit, pressed: bool) {
        if pressed {
            crate::overlays::keyboard::request_chat_off();
            crate::overlays::keyboard::release_super_for_pointer(app);
        }
        let mut btn = match hit.mode {
            PointerMode::Right => MOUSE_RIGHT,
            PointerMode::Middle => MOUSE_MIDDLE,
            _ => MOUSE_LEFT,
        };

        // Swap left and right buttons if left-handed mode is enabled
        if app.session.config.left_handed_mouse {
            btn = match btn {
                MOUSE_LEFT => MOUSE_RIGHT,
                MOUSE_RIGHT => MOUSE_LEFT,
                other => other,
            };
        }

        // The button that goes up must be the one that went down: the pointer mode
        // (left / right / middle) can change between press and release, and a release
        // sent for another button left e.g. the middle button held in the system, so
        // nothing on the monitor could be clicked any more.
        {
            let mut held = HELD_BTN.lock().unwrap();
            let slot = hit.pointer.min(held.len() - 1);
            if pressed {
                if let Some(old) = held[slot].take() {
                    log::info!("click: releasing still-held btn={old:#x} before a new press");
                    app.hid_provider.inner.send_button(old, false);
                }
                held[slot] = Some(btn);
            } else if let Some(down_btn) = held[slot].take() {
                if down_btn != btn {
                    log::info!("click: up for btn={btn:#x} -> releasing pressed btn={down_btn:#x}");
                }
                btn = down_btn;
            }
        }

        if pressed {
            set_next_move(app.session.config.click_freeze_time_ms as _);
        }

        let pos = self.mouse_transform.transform_point2(hit.uv);
        log::info!(
            "click: {} btn={:#x} uv={:?} screen_pos={:?} pointer={}",
            if pressed { "down" } else { "up" },
            btn,
            hit.uv,
            pos,
            hit.pointer
        );
        if pressed {
            // move to the exact click spot first, even during the post-click move freeze
            let spot = click_spot(
                &mut LAST_CLICK.lock().unwrap(),
                now_millis(),
                app.session.config.click_freeze_time_ms.max(0) as _,
                pos,
                self.logical_size.x * DOUBLE_CLICK_SLOP,
            );
            app.hid_provider
                .inner
                .mouse_move(DVec2::new(spot.x as _, spot.y as _));
        }
        app.hid_provider.inner.send_button(btn, pressed);
    }

    fn on_scroll(&mut self, app: &mut AppState, _hit: &PointerHit, mut delta: WheelDelta) {
        crate::overlays::keyboard::request_chat_off();
        // convert to v120 value; maximum deflect scrolls at half speed
        delta.x *= 60.0;
        delta.y *= 60.0;
        app.hid_provider.inner.wheel(delta);
    }

    fn on_left(&mut self, _app: &mut AppState, _hand: usize) {}

    fn get_interaction_transform(&mut self) -> Option<Affine2> {
        self.interaction_transform
    }
    fn get_attrib(&self, attrib: BackendAttrib) -> Option<BackendAttribValue> {
        match attrib {
            BackendAttrib::Stereo => self.stereo.map(BackendAttribValue::Stereo),
            BackendAttrib::MouseTransform => Some(BackendAttribValue::MouseTransform(
                self.mouse_transform_override,
            )),
            BackendAttrib::StereoFullFrame => {
                Some(BackendAttribValue::StereoFullFrame(self.stereo_full_frame))
            }
            BackendAttrib::StereoAdjustMouse => Some(BackendAttribValue::StereoAdjustMouse(
                self.stereo_adjust_mouse,
            )),
            _ => None,
        }
    }
    fn set_attrib(&mut self, _app: &mut AppState, value: BackendAttribValue) -> bool {
        match value {
            BackendAttribValue::Stereo(new) => {
                if let Some(stereo) = self.stereo.as_mut() {
                    log::debug!("{}: stereo: {stereo:?} → {new:?}", self.name);
                    *stereo = new;
                    if let Some(pipeline) = self.pipeline.as_mut() {
                        pipeline.ensure_stereo(new);
                    }
                    true
                } else {
                    false
                }
            }
            BackendAttribValue::MouseTransform(new) => {
                self.mouse_transform_override = new;
                let frame_transform = mouse_transform_to_transform(new);
                self.apply_mouse_transform_with_override(frame_transform);
                true
            }
            BackendAttribValue::StereoFullFrame(new) => {
                self.stereo_full_frame = new;
                true
            }
            BackendAttribValue::StereoAdjustMouse(new) => {
                self.stereo_adjust_mouse = new;
                let frame_transform = mouse_transform_to_transform(self.mouse_transform_override);
                self.apply_mouse_transform_with_override(frame_transform);
                true
            }
            _ => false,
        }
    }
}

const fn mouse_transform_to_transform(mouse_transform: MouseTransform) -> Transform {
    match mouse_transform {
        MouseTransform::Default => Transform::Undefined,
        MouseTransform::Normal => Transform::Normal,
        MouseTransform::Rotated90 => Transform::Rotated90,
        MouseTransform::Rotated180 => Transform::Rotated180,
        MouseTransform::Rotated270 => Transform::Rotated270,
        MouseTransform::Flipped => Transform::Flipped,
        MouseTransform::Flipped90 => Transform::Flipped90,
        MouseTransform::Flipped180 => Transform::Flipped180,
        MouseTransform::Flipped270 => Transform::Flipped270,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREEZE: u64 = 300;
    const SLOP: f32 = 80.0;

    fn click(last: &mut Option<LastClick>, now: u64, x: f32, y: f32) -> (f32, f32) {
        click_spot(last, now, FREEZE, vec2(x, y), SLOP).into()
    }

    #[test]
    fn shaky_double_click_stays_on_the_first_spot() {
        let mut last = None;
        assert_eq!(click(&mut last, 1000, 500.0, 500.0), (500.0, 500.0));
        assert_eq!(click(&mut last, 1200, 530.0, 480.0), (500.0, 500.0));
        // the third press of a triple click: the freeze runs on from the second one
        assert_eq!(click(&mut last, 1450, 470.0, 520.0), (500.0, 500.0));
    }

    #[test]
    fn single_clicks_go_where_they_are_aimed() {
        let mut last = None;
        click(&mut last, 1000, 500.0, 500.0);
        assert_eq!(click(&mut last, 1301, 510.0, 500.0), (510.0, 500.0));
    }

    #[test]
    fn quick_click_elsewhere_is_not_pulled_back() {
        let mut last = None;
        click(&mut last, 1000, 500.0, 500.0);
        assert_eq!(click(&mut last, 1100, 900.0, 500.0), (900.0, 500.0));
        // and becomes the spot for its own double click
        assert_eq!(click(&mut last, 1200, 905.0, 505.0), (900.0, 500.0));
    }

    #[test]
    fn hand_moving_on_while_clicking_is_followed() {
        let mut last = None;
        let spots: Vec<_> = (0..5)
            .map(|i| click(&mut last, 1000 + i * 100, i as f32 * 30.0, 0.0).0)
            .collect();
        assert_eq!(spots, [0.0, 0.0, 0.0, 90.0, 90.0]);
    }
}
