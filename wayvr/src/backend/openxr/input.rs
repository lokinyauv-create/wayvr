use std::{
    array::from_fn,
    mem::transmute,
    time::{Duration, Instant},
};

use glam::{Affine3A, FloatExt, Quat, Vec3, bool};
use libmonado::{self as mnd, DeviceLogic};
use openxr::{self as xr, Quaternionf, Vector2f, Vector3f};
use wlx_common::{
    config::HandsfreePointer,
    openxr_actions::{OneOrMany, load_xr_input_profiles},
    openxr_bindings_schema::DEFAULT_BUTTON_THRESHOLDS,
};

use crate::{
    backend::input::{
        Haptics, InputState, Pointer, PointerState, TrackedDevice, TrackedDeviceRole,
    },
    state::{AppSession, AppState},
};

use super::{XrState, helpers::posef_to_transform};

static CLICK_TIMES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(500),
    Duration::from_millis(750),
];

/// Inputs of the Valve Index controllers that can be assigned in "press a button" mode
pub(super) const LEARN_INPUTS: &[&str] = &[
    "trackpad/touch",
    "trackpad/force",
    "a/click",
    "b/click",
    "system/click",
    "thumbstick/click",
    "thumbstick/touch",
    "trigger/click",
    "squeeze/force",
];

/// Live state of the Index controller inputs, to animate the 3D model (trigger, grip, stick, pad, buttons)
#[derive(Clone, Copy, Default)]
pub(super) struct HandInputs {
    pub trigger: f32,
    pub squeeze: f32,
    pub stick: [f32; 2],
    pub stick_click: bool,
    pub pad: [f32; 2],
    pub pad_touch: bool,
    pub a: bool,
    pub b: bool,
    pub system: bool,
}

/// Float and 2D actions per hand, bound only for the Index controllers
pub(super) struct AnalogActions {
    side: &'static str,
    trigger: xr::Action<f32>,
    squeeze: xr::Action<f32>,
    stick: xr::Action<Vector2f>,
    pad: xr::Action<Vector2f>,
}

/// One boolean action per hand and input, bound only for the Index controllers
pub(super) struct LearnAction {
    side: &'static str,
    input: &'static str,
    action: xr::Action<bool>,
}

pub(super) struct OpenXrInputSource {
    learn: Vec<LearnAction>,
    /// press-a-button mode counts only after every button was released once (a thumb resting on the trackpad)
    learn_armed: bool,
    action_set: xr::ActionSet,
    pointers: [OpenXrPointer; 2],
    handsfree_pointer: OpenXrPointer,
    /// the `grip` pose of each real controller in stage space (where a 3D model is drawn)
    pub grip_poses: [Option<Affine3A>; 2],
    analog: Vec<AnalogActions>,
    /// what the Index buttons/triggers/sticks do right now, left then right
    pub hand_inputs: [HandInputs; 2],
}

static GRAB_FORCE_ON: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// the pressure (`squeeze/force`) at which a grab may start; follows the setting
fn grab_force_on() -> f32 {
    let v = f32::from_bits(GRAB_FORCE_ON.load(std::sync::atomic::Ordering::Relaxed));
    if v == 0.0 { 0.10 } else { v }
}

pub(super) struct OpenXrPointer {
    source: OpenXrHandSource,
    space: xr::Space,
    grip_space: xr::Space,
    /// skeleton of the controller (XR_EXT_hand_tracking), made on first use
    hand_tracker: Option<xr::HandTracker>,
    hand_tracker_failed: bool,
    /// frames in a row with a firm squeeze but an "open" skeleton
    grab_since: Option<std::time::Instant>,
}

/// How curled the fist is, 0 (open) .. 1 (closed): the middle, ring and little fingers together.
/// A finger's curl is how much shorter the straight line proximal→tip is than the finger's bones.
fn fist_curl(joints: &xr::HandJointLocations) -> Option<f32> {
    use xr::HandJoint as J;
    let pos = |j: J| {
        let l = &joints[j.into_raw() as usize];
        l.location_flags
            .contains(xr::SpaceLocationFlags::POSITION_VALID)
            .then(|| glam::Vec3::new(l.pose.position.x, l.pose.position.y, l.pose.position.z))
    };
    let finger = |prox: J, inter: J, dist: J, tip: J| -> Option<f32> {
        let (p, i, d, t) = (pos(prox)?, pos(inter)?, pos(dist)?, pos(tip)?);
        let bones = p.distance(i) + i.distance(d) + d.distance(t);
        if bones < 0.02 {
            return None;
        }
        let ratio = p.distance(t) / bones; // 1.0 straight, ~0.4 fully curled
        Some(((1.0 - ratio) / 0.55).clamp(0.0, 1.0))
    };
    let c = [
        finger(J::MIDDLE_PROXIMAL, J::MIDDLE_INTERMEDIATE, J::MIDDLE_DISTAL, J::MIDDLE_TIP)?,
        finger(J::RING_PROXIMAL, J::RING_INTERMEDIATE, J::RING_DISTAL, J::RING_TIP)?,
        finger(J::LITTLE_PROXIMAL, J::LITTLE_INTERMEDIATE, J::LITTLE_DISTAL, J::LITTLE_TIP)?,
    ];
    Some((c[0] + c[1] + c[2]) / 3.0)
}

pub struct MultiClickHandler<const COUNT: usize> {
    name: String,
    action_f32: xr::Action<f32>,
    action_bool: xr::Action<bool>,
    previous: [Instant; COUNT],
    held_active: bool,
    held_inactive: bool,
}

impl<const COUNT: usize> MultiClickHandler<COUNT> {
    fn new(action_set: &xr::ActionSet, action_name: &str, side: &str) -> anyhow::Result<Self> {
        let name = format!("{side}_{COUNT}-{action_name}");
        let name_f32 = format!("{name}_value");

        let action_bool = action_set.create_action::<bool>(&name, &name, &[])?;
        let action_f32 = action_set.create_action::<f32>(&name_f32, &name_f32, &[])?;

        Ok(Self {
            name,
            action_f32,
            action_bool,
            previous: from_fn(|_| Instant::now()),
            held_active: false,
            held_inactive: false,
        })
    }
    /// raw 0..1 of the bound float action (1.0 while a bool binding is pressed)
    fn value<G>(&self, session: &xr::Session<G>) -> f32 {
        let mut best = 0.0f32;
        if let Ok(s) = self.action_f32.state(session, xr::Path::NULL)
            && s.is_active
        {
            best = s.current_state;
        }
        if let Ok(s) = self.action_bool.state(session, xr::Path::NULL)
            && s.is_active
            && s.current_state
        {
            best = 1.0;
        }
        best
    }

    fn check<G>(&mut self, session: &xr::Session<G>, threshold: f32) -> anyhow::Result<bool> {
        let res = self.action_bool.state(session, xr::Path::NULL)?;
        let mut state = res.is_active && res.current_state;

        if !state {
            let res = self.action_f32.state(session, xr::Path::NULL)?;
            state = res.is_active && res.current_state >= threshold - 0.001;
        }

        if !state {
            self.held_active = false;
            self.held_inactive = false;
            return Ok(false);
        }

        if self.held_active {
            return Ok(true);
        }

        if self.held_inactive {
            return Ok(false);
        }

        let passed = self
            .previous
            .iter()
            .all(|instant| instant.elapsed() < CLICK_TIMES[COUNT]);

        if passed {
            log::trace!("{}: passed", self.name);
            self.held_active = true;
            self.held_inactive = false;

            // reset to no prior clicks
            let long_ago = Instant::now().checked_sub(Duration::from_secs(10)).unwrap();
            self.previous
                .iter_mut()
                .for_each(|instant| *instant = long_ago);
        } else if COUNT > 0 {
            log::trace!("{}: rotate", self.name);
            self.previous.rotate_right(1);
            self.previous[0] = Instant::now();
            self.held_inactive = true;
        }

        Ok(passed)
    }
}

pub struct CustomClickAction {
    single: MultiClickHandler<0>,
    double: MultiClickHandler<1>,
    triple: MultiClickHandler<2>,
    threshold: [f32; 2],
}

impl CustomClickAction {
    pub fn new(action_set: &xr::ActionSet, name: &str, side: &str) -> anyhow::Result<Self> {
        let single = MultiClickHandler::new(action_set, name, side)?;
        let double = MultiClickHandler::new(action_set, name, side)?;
        let triple = MultiClickHandler::new(action_set, name, side)?;

        Ok(Self {
            single,
            double,
            triple,
            threshold: DEFAULT_BUTTON_THRESHOLDS,
        })
    }

    /// the raw squeeze (0..1) of the bound float action, or 1.0 while a bool binding is pressed
    pub fn value<G>(&self, session: &xr::Session<G>) -> f32 {
        self.single
            .value(session)
            .max(self.double.value(session))
            .max(self.triple.value(session))
    }

    pub const fn set_threshold(&mut self, threshold: [f32; 2]) {
        self.threshold = threshold;
    }

    pub fn state(&mut self, before: bool, state: &XrState) -> anyhow::Result<bool> {
        let threshold = if before {
            self.threshold[0]
        } else {
            self.threshold[1]
        };

        Ok(self.single.check(&state.session, threshold)?
            || self.double.check(&state.session, threshold)?
            || self.triple.check(&state.session, threshold)?)
    }
}

pub(super) struct OpenXrHandSource {
    pose: xr::Action<xr::Posef>,
    grip: xr::Action<xr::Posef>,
    click: CustomClickAction,
    grab: CustomClickAction,
    /// real pressure on the grip (Index `squeeze/force`): touching the sensors gives none
    grab_force: xr::Action<f32>,
    alt_click: CustomClickAction,
    show_hide: CustomClickAction,
    toggle_dashboard: CustomClickAction,
    space_drag: CustomClickAction,
    space_rotate: CustomClickAction,
    space_reset: CustomClickAction,
    space_gravity: CustomClickAction,
    fix_floor: CustomClickAction,
    snap_turn_left: CustomClickAction,
    snap_turn_right: CustomClickAction,
    modifier_right: CustomClickAction,
    modifier_middle: CustomClickAction,
    move_mouse: CustomClickAction,
    scroll: xr::Action<Vector2f>,
    haptics: xr::Action<xr::Haptic>,
}

impl OpenXrInputSource {
    pub fn new(xr: &XrState) -> anyhow::Result<Self> {
        let mut action_set =
            xr.session
                .instance()
                .create_action_set("wayvr", "WayVR Actions", 0)?;

        let mut left_source = OpenXrHandSource::new(&mut action_set, "left")?;
        let mut right_source = OpenXrHandSource::new(&mut action_set, "right")?;
        let mut fallback_source = OpenXrHandSource::new(&mut action_set, "handsfree")?;

        let mut learn = Vec::new();
        for side in ["left", "right"] {
            for input in LEARN_INPUTS {
                let name = format!("learn_{side}_{}", input.replace('/', "_"));
                learn.push(LearnAction {
                    side,
                    input,
                    action: action_set.create_action::<bool>(&name, &name, &[])?,
                });
            }
        }

        let mut analog = Vec::new();
        for side in ["left", "right"] {
            analog.push(AnalogActions {
                side,
                trigger: action_set.create_action::<f32>(&format!("anim_{side}_trigger"), &format!("anim {side} trigger"), &[])?,
                squeeze: action_set.create_action::<f32>(&format!("anim_{side}_squeeze"), &format!("anim {side} squeeze"), &[])?,
                stick: action_set.create_action::<Vector2f>(&format!("anim_{side}_stick"), &format!("anim {side} stick"), &[])?,
                pad: action_set.create_action::<Vector2f>(&format!("anim_{side}_pad"), &format!("anim {side} pad"), &[])?,
            });
        }

        let mut hands: [&mut OpenXrHandSource; 3] =
            [&mut left_source, &mut right_source, &mut fallback_source];
        suggest_bindings(&xr.instance, &mut hands, &learn, &analog);

        xr.session.attach_action_sets(&[&action_set])?;

        Ok(Self {
            learn,
            learn_armed: false,
            action_set,
            pointers: [
                OpenXrPointer::new(xr, left_source)?,
                OpenXrPointer::new(xr, right_source)?,
            ],
            handsfree_pointer: OpenXrPointer::new(xr, fallback_source)?,
            grip_poses: [None, None],
            analog,
            hand_inputs: [HandInputs::default(); 2],
        })
    }

    pub fn haptics(&self, xr: &XrState, hand: usize, haptics: &Haptics) {
        let action = &self.pointers[hand].source.haptics;

        let duration_nanos = f64::from(haptics.duration) * 1_000_000_000.0;

        let _ = action.apply_feedback(
            &xr.session,
            xr::Path::NULL,
            &xr::HapticVibration::new()
                .amplitude(haptics.intensity)
                .frequency(haptics.frequency)
                .duration(xr::Duration::from_nanos(duration_nanos as _)),
        );
    }

    pub fn update(&mut self, xr: &XrState, app: &mut AppState) -> anyhow::Result<()> {
        xr.session.sync_actions(&[(&self.action_set).into()])?;

        // grab sensitivity from the settings: starts at the chosen squeeze, lets go 0.05 below it (as in SteamVR)
        let grab_on = app.session.config.grab_sensitivity.clamp(0.15, 0.95);
        for p in &mut self.pointers {
            p.source.grab.set_threshold([(grab_on - 0.05).max(0.05), grab_on]);
        }
        wlx_common::grab_live::publish_start(grab_on);
        GRAB_FORCE_ON.store(app.session.config.grab_force.clamp(0.02, 0.6).to_bits(), std::sync::atomic::Ordering::Relaxed);

        if app.input_state.learn_mode {
            let mut pressed = None;
            for l in &self.learn {
                let state = l.action.state(&xr.session, xr::Path::NULL)?;
                if state.is_active && state.current_state {
                    pressed = Some(format!("{}:{}", l.side, l.input));
                    break;
                }
            }
            match pressed {
                None => self.learn_armed = true,
                Some(p) if self.learn_armed => {
                    app.input_state.learned = Some(p);
                    app.input_state.learn_mode = false;
                    self.learn_armed = false;
                }
                Some(_) => {}
            }
        } else {
            self.learn_armed = false;
        }

        let loc = xr.view.locate(&xr.stage, xr.predicted_display_time)?;
        let hmd = posef_to_transform(&loc.pose);
        let mut hmd_tracked = true;
        if loc
            .location_flags
            .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        {
            app.input_state.hmd.matrix3 = hmd.matrix3;
        } else {
            hmd_tracked = false;
        }

        if loc
            .location_flags
            .contains(xr::SpaceLocationFlags::POSITION_VALID)
        {
            app.input_state.hmd.translation = hmd.translation;
        } else {
            hmd_tracked = false;
        }

        let mut any_tracked = false;
        let old_handsfree = app.session.config.handsfree_pointer;

        if app.input_state.picking_focus.is_none() {
            let should_disable_lerp = app.input_state.should_disable_lerp();
            for i in 0..2 {
                let pointer = &mut app.input_state.pointers[i];
                self.pointers[i].update(pointer, xr, &app.session, !should_disable_lerp)?;
                any_tracked |= pointer.tracked;
            }
        } else {
            app.session.config.handsfree_pointer = app.session.config.handsfree_alt_tab.into();

            app.input_state.handsfree_state.scroll_x =
                app.input_state.handsfree_state.scroll_x.lerp(0.0, 0.7);
            app.input_state.handsfree_state.scroll_y =
                app.input_state.handsfree_state.scroll_y.lerp(0.0, 0.7);

            let ptr1 = &mut app.input_state.pointers[1];
            ptr1.before = ptr1.now;
            ptr1.now = PointerState::default();
            ptr1.tracked = false;
        }

        for i in 0..2 {
            let a = &self.analog[i];
            let pressed = |side: &str, input: &str| {
                self.learn
                    .iter()
                    .find(|l| l.side == side && l.input == input)
                    .and_then(|l| l.action.state(&xr.session, xr::Path::NULL).ok())
                    .is_some_and(|st| st.is_active && st.current_state)
            };
            let side = a.side;
            let f = |x: &xr::Action<f32>| {
                x.state(&xr.session, xr::Path::NULL)
                    .ok()
                    .filter(|st| st.is_active)
                    .map_or(0.0, |st| st.current_state)
            };
            let v2 = |x: &xr::Action<Vector2f>| {
                x.state(&xr.session, xr::Path::NULL)
                    .ok()
                    .filter(|st| st.is_active)
                    .map_or([0.0; 2], |st| [st.current_state.x, st.current_state.y])
            };
            self.hand_inputs[i] = HandInputs {
                trigger: f(&a.trigger),
                squeeze: f(&a.squeeze),
                stick: v2(&a.stick),
                stick_click: pressed(side, "thumbstick/click"),
                pad: v2(&a.pad),
                pad_touch: pressed(side, "trackpad/touch"),
                a: pressed(side, "a/click"),
                b: pressed(side, "b/click"),
                system: pressed(side, "system/click"),
            };
        }

        for i in 0..2 {
            self.grip_poses[i] = match self.pointers[i]
                .grip_space
                .locate(&xr.stage, xr.predicted_display_time)
            {
                Ok(loc)
                    if loc.location_flags.contains(
                        xr::SpaceLocationFlags::ORIENTATION_VALID
                            | xr::SpaceLocationFlags::POSITION_VALID,
                    ) =>
                {
                    Some(posef_to_transform(&loc.pose))
                }
                _ => None,
            };
        }

        if !any_tracked {
            self.handsfree_pointer.update_handsfree(
                &mut app.input_state.pointers[0],
                xr,
                &app.session,
                hmd,
                hmd_tracked,
                &app.input_state.handsfree_state,
            )?;

            app.session.config.handsfree_pointer = old_handsfree;
        }

        Ok(())
    }

    fn update_device_battery_status(
        device: &mut mnd::Device,
        role: TrackedDeviceRole,
        input_state: &mut InputState,
    ) {
        if let Ok(status) = device.battery_status()
            && status.present
        {
            let serial = device.serial().ok();
            let (role, set) = if role == TrackedDeviceRole::Tracker {
                // not an active hand: a second pair of controllers gets its own hand icon and number
                crate::backend::input::extra_device_role(serial.as_deref())
            } else {
                (
                    role,
                    serial
                        .as_deref()
                        .and_then(crate::backend::input::controller_set)
                        .map_or(0, |(n, _)| n),
                )
            };
            input_state.devices.push(TrackedDevice {
                soc: Some(status.charge),
                charging: status.charging,
                role,
                set,
            });
            log::debug!(
                "Device {} role {:#?}: {:.0}% (charging {})",
                device.index,
                role,
                status.charge * 100.0f32,
                status.charging
            );
        }
    }

    pub fn update_devices(app: &mut AppState) -> bool {
        let Some(monado) = &mut app.monado_state else {
            return false; // monado not available
        };

        let old_sig = crate::backend::input::device_signature(&app.input_state.devices);
        app.input_state.devices.clear();

        let roles = [
            (mnd::DeviceRole::Head, TrackedDeviceRole::Hmd),
            (mnd::DeviceRole::Eyes, TrackedDeviceRole::None),
            (mnd::DeviceRole::Left, TrackedDeviceRole::LeftHand),
            (mnd::DeviceRole::Right, TrackedDeviceRole::RightHand),
            (mnd::DeviceRole::Gamepad, TrackedDeviceRole::None),
            (
                mnd::DeviceRole::HandTrackingLeft,
                TrackedDeviceRole::LeftHand,
            ),
            (
                mnd::DeviceRole::HandTrackingRight,
                TrackedDeviceRole::RightHand,
            ),
        ];
        let mut seen = Vec::<u32>::with_capacity(32);

        for (mnd_role, wlx_role) in roles {
            let device = monado.ipc.device_from_role(mnd_role);
            if let Ok(mut device) = device
                && !seen.contains(&device.index)
            {
                seen.push(device.index);
                Self::update_device_battery_status(&mut device, wlx_role, &mut app.input_state);
            }
        }
        if let Ok(devices) = monado.ipc.devices() {
            for mut device in devices {
                if !seen.contains(&device.index) {
                    // trackers, and any other device that reports a battery (a second pair of
                    // controllers, say): shown in the list, so it is visible when it has charged
                    let role = TrackedDeviceRole::Tracker;
                    Self::update_device_battery_status(&mut device, role, &mut app.input_state);
                }
            }
        }

        app.input_state.devices.sort_by(|a, b| {
            u8::from(a.soc.is_none())
                .cmp(&u8::from(b.soc.is_none()))
                .then((a.role as u8).cmp(&(b.role as u8)))
                .then(a.set.cmp(&b.set))
                .then(a.soc.unwrap_or(999.).total_cmp(&b.soc.unwrap_or(999.)))
        });

        let new_sig = crate::backend::input::device_signature(&app.input_state.devices);
        crate::backend::input::log_battery_changes(&old_sig, &new_sig);
        old_sig != new_sig
    }
}

impl OpenXrPointer {
    pub(super) fn new(xr: &XrState, source: OpenXrHandSource) -> Result<Self, xr::sys::Result> {
        let space = source
            .pose
            .create_space(&xr.session, xr::Path::NULL, xr::Posef::IDENTITY)?;

        let grip_space = source
            .grip
            .create_space(&xr.session, xr::Path::NULL, xr::Posef::IDENTITY)?;

        Ok(Self {
            hand_tracker: None,
            hand_tracker_failed: false,
            grab_since: None,
            source,
            space,
            grip_space,
        })
    }

    pub(super) fn update_handsfree(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        session: &AppSession,
        hmd: Affine3A,
        hmd_tracked: bool,
        handsfree_state: &PointerState,
    ) -> anyhow::Result<()> {
        match session.config.handsfree_pointer {
            HandsfreePointer::None => return Ok(()),
            HandsfreePointer::Hmd | HandsfreePointer::HmdOnly => {
                pointer.tracked = hmd_tracked;
                pointer.raw_pose = hmd;
                pointer.pose = hmd;
                let (cur_quat, cur_pos) =
                    (Quat::from_affine3(&pointer.pose), pointer.pose.translation);

                let (new_quat, new_pos) = (Quat::from_affine3(&hmd), Vec3::from(hmd.translation));
                let lerp_factor =
                    (1.0 / (xr.fps / 100.0) * session.config.pointer_lerp_factor).clamp(0.1, 1.0);
                pointer.raw_pose = Affine3A::from_rotation_translation(new_quat, new_pos);
                pointer.pose = Affine3A::from_rotation_translation(
                    cur_quat.lerp(new_quat, lerp_factor),
                    cur_pos.lerp(new_pos.into(), lerp_factor).into(),
                );
            }
            HandsfreePointer::EyeTracking | HandsfreePointer::EyeTrackingOnly => {
                // more aggressive smoothing for eye
                self.pointer_load_pose(
                    pointer,
                    xr,
                    Some(session.config.pointer_lerp_factor * 0.5),
                )?;
            }
        }

        pointer.handsfree = pointer.tracked;
        if matches!(
            session.config.handsfree_pointer,
            HandsfreePointer::HmdOnly | HandsfreePointer::EyeTrackingOnly
        ) {
            // input from wayvrctl
            pointer.now.click = handsfree_state.click;
            pointer.now.grab = handsfree_state.grab;
            pointer.now.grab_float = handsfree_state.grab_float;
            pointer.now.click_modifier_right = handsfree_state.click_modifier_right;
            pointer.now.click_modifier_middle = handsfree_state.click_modifier_middle;
            pointer.now.scroll_y = handsfree_state.scroll_y;

            // skip action loading
            return Ok(());
        }

        self.pointer_load_actions(pointer, xr)?;
        pointer.now.click_modifier_right = handsfree_state.click_modifier_right;
        pointer.now.click_modifier_middle = handsfree_state.click_modifier_middle;
        pointer.now.scroll_y = handsfree_state.scroll_y;

        Ok(())
    }

    pub(super) fn update(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        session: &AppSession,
        do_lerp: bool,
    ) -> anyhow::Result<()> {
        pointer.handsfree = false;
        self.pointer_load_pose(
            pointer,
            xr,
            if do_lerp {
                Some(session.config.pointer_lerp_factor)
            } else {
                None
            },
        )?;
        self.pointer_load_actions(pointer, xr)?;

        Ok(())
    }

    fn pointer_load_pose(
        &mut self,
        pointer: &mut Pointer,
        xr: &XrState,
        lerp_factor: Option<f32>,
    ) -> anyhow::Result<()> {
        let location = self.space.locate(&xr.stage, xr.predicted_display_time)?;
        if location
            .location_flags
            .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        {
            let (cur_quat, cur_pos) = (Quat::from_affine3(&pointer.pose), pointer.pose.translation);

            let (new_quat, new_pos) = unsafe {
                (
                    transmute::<Quaternionf, Quat>(location.pose.orientation),
                    transmute::<Vector3f, Vec3>(location.pose.position),
                )
            };

            pointer.raw_pose = Affine3A::from_rotation_translation(new_quat, new_pos);
            if let Some(lerp_factor) = lerp_factor {
                let lerp_factor = (1.0 / (xr.fps / 100.0) * lerp_factor).clamp(0.1, 1.0);
                pointer.pose = Affine3A::from_rotation_translation(
                    cur_quat.lerp(new_quat, lerp_factor),
                    cur_pos.lerp(new_pos.into(), lerp_factor).into(),
                );
            } else {
                pointer.pose = pointer.raw_pose; // no lerp
            }
            pointer.tracked = true;
            // a runtime that never says "tracked" would block every touch: then "valid" has to do
            static SAYS_TRACKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            let seen = location.location_flags.contains(xr::SpaceLocationFlags::POSITION_TRACKED);
            if seen {
                SAYS_TRACKED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            pointer.pos_seen = location.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID)
                && (seen || !SAYS_TRACKED.load(std::sync::atomic::Ordering::Relaxed));
        } else {
            pointer.tracked = false;
            pointer.pos_seen = false;
        }
        Ok(())
    }

    fn fist_curl(&mut self, idx: usize, xr: &XrState) -> Option<f32> {
        xr.instance.exts().ext_hand_tracking.as_ref()?;
        if self.hand_tracker.is_none() && !self.hand_tracker_failed {
            let hand = if idx == 0 { xr::Hand::LEFT } else { xr::Hand::RIGHT };
            match xr.session.create_hand_tracker(hand) {
                Ok(t) => self.hand_tracker = Some(t),
                Err(e) => {
                    log::warn!("Hand tracker for grab (hand {idx}) not available: {e:?}");
                    self.hand_tracker_failed = true;
                }
            }
        }
        let tracker = self.hand_tracker.as_ref()?;
        let joints = xr
            .stage
            .locate_hand_joints(tracker, xr.predicted_display_time)
            .ok()??;
        fist_curl(&joints)
    }

    fn pointer_load_actions(&mut self, pointer: &mut Pointer, xr: &XrState) -> anyhow::Result<()> {
        pointer.now.click = self.source.click.state(pointer.before.click, xr)?;

        // Like VRChat sees it (xrizer, SteamVR's default grab binding): the grip value alone decides.
        // The middle, ring and little fingers all follow `squeeze/value`, so "the whole fist closed"
        // IS a high squeeze: it starts at the slider value (0.70 = SteamVR's default) and lets go
        // 0.05 below it. Free movement of single fingers never reaches it. A short confirmation
        // (100 ms) keeps one-frame spikes from grabbing.
        let squeezed = self.source.grab.state(pointer.before.grab, xr)?;
        // Real pressure is required as well: resting fingers on the sensors raise `squeeze/value`
        // but give no `squeeze/force`. Without a force reading (profile without it) the value decides.
        let force_state = self.source.grab_force.state(&xr.session, xr::Path::NULL).ok();
        let force = force_state.as_ref().filter(|f| f.is_active).map(|f| f.current_state);
        let f_on = grab_force_on();
        let force_ok = force.is_none_or(|f| f >= if pointer.before.grab { f_on * 0.6 } else { f_on });
        wlx_common::grab_live::publish_force(pointer.idx, force);
        let squeezed = squeezed && force_ok;
        let confirmed = if !squeezed {
            self.grab_since = None;
            false
        } else if pointer.before.grab {
            true
        } else {
            let since = *self.grab_since.get_or_insert_with(std::time::Instant::now);
            since.elapsed() >= std::time::Duration::from_millis(100)
        };
        pointer.now.grab = confirmed;
        let curl = self.fist_curl(pointer.idx, xr); // only shown beside the slider
        wlx_common::grab_live::publish_trigger(pointer.idx, self.source.click.value(&xr.session));
        wlx_common::grab_live::publish(pointer.idx, self.source.grab.value(&xr.session), pointer.now.grab);
        wlx_common::grab_live::publish_curl(pointer.idx, curl);

        let scroll = self
            .source
            .scroll
            .state(&xr.session, xr::Path::NULL)?
            .current_state;

        pointer.now.scroll_x = scroll.x;
        pointer.now.scroll_y = scroll.y;

        pointer.now.alt_click = self.source.alt_click.state(pointer.before.alt_click, xr)?;

        pointer.now.show_hide = self.source.show_hide.state(pointer.before.show_hide, xr)?;

        pointer.now.click_modifier_right = self
            .source
            .modifier_right
            .state(pointer.before.click_modifier_right, xr)?;

        pointer.now.toggle_dashboard = self
            .source
            .toggle_dashboard
            .state(pointer.before.toggle_dashboard, xr)?;

        pointer.now.click_modifier_middle = self
            .source
            .modifier_middle
            .state(pointer.before.click_modifier_middle, xr)?;

        pointer.now.move_mouse = self
            .source
            .move_mouse
            .state(pointer.before.move_mouse, xr)?;

        pointer.now.space_drag = self
            .source
            .space_drag
            .state(pointer.before.space_drag, xr)?;

        pointer.now.space_rotate = self
            .source
            .space_rotate
            .state(pointer.before.space_rotate, xr)?;

        pointer.now.space_reset = self
            .source
            .space_reset
            .state(pointer.before.space_reset, xr)?;

        pointer.now.space_gravity = self
            .source
            .space_gravity
            .state(pointer.before.space_gravity, xr)?;

        pointer.now.fix_floor = self
            .source
            .fix_floor
            .state(pointer.before.fix_floor, xr)?;

        pointer.now.snap_turn_left = self
            .source
            .snap_turn_left
            .state(pointer.before.snap_turn_left, xr)?;

        pointer.now.snap_turn_right = self
            .source
            .snap_turn_right
            .state(pointer.before.snap_turn_right, xr)?;

        Ok(())
    }
}

// supported action types: Haptic, Posef, Vector2f, f32, bool
impl OpenXrHandSource {
    pub(super) fn new(action_set: &mut xr::ActionSet, side: &str) -> anyhow::Result<Self> {
        let action_pose = action_set.create_action::<xr::Posef>(
            &format!("{side}_hand"),
            &format!("{side} hand pose"),
            &[],
        )?;

        let action_grip = action_set.create_action::<xr::Posef>(
            &format!("{side}_grip"),
            &format!("{side} grip pose"),
            &[],
        )?;

        let action_scroll = action_set.create_action::<Vector2f>(
            &format!("{side}_scroll"),
            &format!("{side} hand scroll"),
            &[],
        )?;
        let action_haptics = action_set.create_action::<xr::Haptic>(
            &format!("{side}_haptics"),
            &format!("{side} hand haptics"),
            &[],
        )?;

        Ok(Self {
            pose: action_pose,
            grip: action_grip,
            click: CustomClickAction::new(action_set, "click", side)?,
            grab: CustomClickAction::new(action_set, "grab", side)?,
            grab_force: action_set.create_action::<f32>(&format!("{side}_grab_force"), &format!("{side} grab force"), &[])?,
            scroll: action_scroll,
            alt_click: CustomClickAction::new(action_set, "alt_click", side)?,
            show_hide: CustomClickAction::new(action_set, "show_hide", side)?,
            toggle_dashboard: CustomClickAction::new(action_set, "toggle_dashboard", side)?,
            space_drag: CustomClickAction::new(action_set, "space_drag", side)?,
            space_rotate: CustomClickAction::new(action_set, "space_rotate", side)?,
            space_reset: CustomClickAction::new(action_set, "space_reset", side)?,
            space_gravity: CustomClickAction::new(action_set, "space_gravity", side)?,
            fix_floor: CustomClickAction::new(action_set, "fix_floor", side)?,
            snap_turn_left: CustomClickAction::new(action_set, "snap_turn_left", side)?,
            snap_turn_right: CustomClickAction::new(action_set, "snap_turn_right", side)?,
            modifier_right: CustomClickAction::new(action_set, "click_modifier_right", side)?,
            modifier_middle: CustomClickAction::new(action_set, "click_modifier_middle", side)?,
            move_mouse: CustomClickAction::new(action_set, "move_mouse", side)?,
            haptics: action_haptics,
        })
    }
}

fn to_paths(maybe_path_str: Option<&str>, instance: &xr::Instance) -> Option<xr::Path> {
    maybe_path_str.and_then(|s| {
        instance
            .string_to_path(s)
            .inspect_err(|_| {
                log::warn!("Invalid binding path: {s}");
            })
            .ok()
    })
}

fn is_bool(path_str: &str) -> bool {
    path_str
        .split('/')
        .next_back()
        .is_some_and(|last| matches!(last, "click" | "touch") || last.starts_with("dpad_"))
}

macro_rules! add_custom {
    ($action:expr, $field:ident, $hands:expr, $bindings:expr, $instance:expr) => {
        if let Some(action) = $action.as_ref() {
            for i in 0..3 {
                let spec = match i {
                    0 => action.left.as_ref(),
                    1 => action.right.as_ref(),
                    2 => action.handsfree.as_ref(),
                    _ => unreachable!(),
                };

                if let Some(spec) = spec {
                    let iter: Box<dyn Iterator<Item = &String>> = match spec {
                        OneOrMany::One(s) => Box::new(std::iter::once(s)),
                        OneOrMany::Many(v) => Box::new(v.iter()),
                    };

                    for s in iter {
                        if let Some(p) = to_paths(Some(s.as_str()), $instance) {
                            if is_bool(s) {
                                if action.triple_click.unwrap_or(false) {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.triple.action_bool,
                                        p,
                                    ));
                                } else if action.double_click.unwrap_or(false) {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.double.action_bool,
                                        p,
                                    ));
                                } else {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.single.action_bool,
                                        p,
                                    ));
                                }
                            } else {
                                if action.triple_click.unwrap_or(false) {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.triple.action_f32,
                                        p,
                                    ));
                                } else if action.double_click.unwrap_or(false) {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.double.action_f32,
                                        p,
                                    ));
                                } else {
                                    $bindings.push(xr::Binding::new(
                                        &$hands[i].$field.single.action_f32,
                                        p,
                                    ));
                                }
                            }
                        };
                    }
                };
            }
        }
    };
}

// TODO: rename this bad func name
macro_rules! add_custom_lr {
    ($action:expr, $field:ident, $hands:expr, $bindings:expr, $instance:expr) => {
        if let Some(action) = $action {
            for i in 0..3 {
                let spec = match i {
                    0 => action.left.as_ref(),
                    1 => action.right.as_ref(),
                    2 => action.handsfree.as_ref(),
                    _ => unreachable!(),
                };

                if let Some(spec) = spec {
                    let iter: Box<dyn Iterator<Item = &String>> = match spec {
                        OneOrMany::One(s) => Box::new(std::iter::once(s)),
                        OneOrMany::Many(v) => Box::new(v.iter()),
                    };

                    for s in iter {
                        if let Some(p) = to_paths(Some(s.as_str()), $instance) {
                            $bindings.push(xr::Binding::new(&$hands[i].$field, p));
                        }
                    }
                };
            }
        };
    };
}

#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
macro_rules! set_threshold_for {
    ($hands:expr, $profile_action:expr, $field:ident) => {
        if let Some(ref profile_action) = $profile_action {
            if let Some(threshold) = profile_action.threshold_left {
                $hands[0].$field.set_threshold(threshold);
            }
            if let Some(threshold) = profile_action.threshold_right {
                $hands[1].$field.set_threshold(threshold);
            }
        }
    };
}

fn suggest_bindings(
    instance: &xr::Instance,
    hands: &mut [&mut OpenXrHandSource; 3],
    learn: &[LearnAction],
    analog: &[AnalogActions],
) {
    let profiles = load_xr_input_profiles();

    for profile in profiles {
        log::debug!("Loading profile {}", profile.profile);

        let Ok(profile_path) = instance.string_to_path(&profile.profile) else {
            log::warn!("Profile not supported: {}", profile.profile);
            continue;
        };

        {
            let mut bindings: Vec<xr::Binding> = vec![];

            let has_hands = profile
                .pose
                .as_ref()
                .is_some_and(|p| p.left.is_some() || p.right.is_some());
            add_custom_lr!(profile.pose, pose, hands, bindings, instance);

            // grip pose of both hands: the 3D controller models are drawn at it
            // (only profiles that have hand poses at all: the eye-gaze one has no grip)
            for (i, side) in ["left", "right"].into_iter().enumerate() {
                if !has_hands {
                    break;
                }
                let path = format!("/user/hand/{side}/input/grip/pose");
                if let Some(p) = to_paths(Some(path.as_str()), instance) {
                    bindings.push(xr::Binding::new(&hands[i].grip, p));
                }
            }
            add_custom_lr!(profile.haptic, haptics, hands, bindings, instance);
            // the scroll action is 2D: it must be bound to the whole stick/pad (".../thumbstick"),
            // not to one of its axes (".../thumbstick/y"), or the runtime ignores the binding
            if let Some(action) = profile.scroll.as_ref() {
                for i in 0..3 {
                    let spec = match i {
                        0 => action.left.as_ref(),
                        1 => action.right.as_ref(),
                        _ => action.handsfree.as_ref(),
                    };
                    let Some(spec) = spec else { continue };
                    let list: Vec<&String> = match spec {
                        OneOrMany::One(s) => vec![s],
                        OneOrMany::Many(v) => v.iter().collect(),
                    };
                    for s in list {
                        let path = s
                            .strip_suffix("/x")
                            .or_else(|| s.strip_suffix("/y"))
                            .unwrap_or(s.as_str());
                        if let Some(p) = to_paths(Some(path), instance) {
                            bindings.push(xr::Binding::new(&hands[i].scroll, p));
                        }
                    }
                }
            }

            add_custom!(profile.click, click, hands, bindings, instance);

            add_custom!(profile.alt_click, alt_click, hands, bindings, instance);

            add_custom!(profile.grab, grab, hands, bindings, instance);

            add_custom!(profile.show_hide, show_hide, hands, bindings, instance);

            add_custom!(
                profile.toggle_dashboard,
                toggle_dashboard,
                hands,
                bindings,
                instance
            );

            add_custom!(profile.space_drag, space_drag, hands, bindings, instance);

            add_custom!(
                profile.space_rotate,
                space_rotate,
                hands,
                bindings,
                instance
            );

            add_custom!(profile.space_reset, space_reset, hands, bindings, instance);

            add_custom!(
                profile.space_gravity,
                space_gravity,
                hands,
                bindings,
                instance
            );

            add_custom!(profile.fix_floor, fix_floor, hands, bindings, instance);

            add_custom!(
                profile.snap_turn_left,
                snap_turn_left,
                hands,
                bindings,
                instance
            );

            add_custom!(
                profile.snap_turn_right,
                snap_turn_right,
                hands,
                bindings,
                instance
            );

            add_custom!(
                profile.click_modifier_right,
                modifier_right,
                hands,
                bindings,
                instance
            );

            add_custom!(
                profile.click_modifier_middle,
                modifier_middle,
                hands,
                bindings,
                instance
            );

            add_custom!(profile.move_mouse, move_mouse, hands, bindings, instance);

            // every Index input, so any button can be assigned by pressing it
            if profile.profile == "/interaction_profiles/valve/index_controller" {
                for l in learn {
                    let path = format!("/user/hand/{}/input/{}", l.side, l.input);
                    if let Some(p) = to_paths(Some(path.as_str()), instance) {
                        bindings.push(xr::Binding::new(&l.action, p));
                    }
                }
                for (i, side) in ["left", "right"].iter().enumerate() {
                    if let Some(p) = to_paths(Some(format!("/user/hand/{side}/input/squeeze/force").as_str()), instance) {
                        bindings.push(xr::Binding::new(&hands[i].grab_force, p));
                    }
                }
                for a in analog {
                    let b = |name: &str| to_paths(Some(format!("/user/hand/{}/input/{name}", a.side).as_str()), instance);
                    if let Some(p) = b("trigger/value") {
                        bindings.push(xr::Binding::new(&a.trigger, p));
                    }
                    if let Some(p) = b("squeeze/value") {
                        bindings.push(xr::Binding::new(&a.squeeze, p));
                    }
                    if let Some(p) = b("thumbstick") {
                        bindings.push(xr::Binding::new(&a.stick, p));
                    }
                    if let Some(p) = b("trackpad") {
                        bindings.push(xr::Binding::new(&a.pad, p));
                    }
                }
            }

            if instance
                .suggest_interaction_profile_bindings(profile_path, &bindings)
                .is_err()
            {
                log::warn!("Could not apply bindings for {}", &profile.profile[22..]);
            } else {
                log::debug!(
                    "Bindings for {} bound successfully.",
                    &profile.profile[22..]
                );
            }
        }

        set_threshold_for!(hands, profile.click, click);
        set_threshold_for!(hands, profile.alt_click, alt_click);
        set_threshold_for!(hands, profile.grab, grab);
        set_threshold_for!(hands, profile.show_hide, show_hide);
        set_threshold_for!(hands, profile.toggle_dashboard, toggle_dashboard);
        set_threshold_for!(hands, profile.space_drag, space_drag);
        set_threshold_for!(hands, profile.space_rotate, space_rotate);
        set_threshold_for!(hands, profile.space_reset, space_reset);
        set_threshold_for!(hands, profile.space_gravity, space_gravity);
        set_threshold_for!(hands, profile.fix_floor, fix_floor);
        set_threshold_for!(hands, profile.snap_turn_left, snap_turn_left);
        set_threshold_for!(hands, profile.snap_turn_right, snap_turn_right);
        set_threshold_for!(hands, profile.click_modifier_right, modifier_right);
        set_threshold_for!(hands, profile.click_modifier_middle, modifier_middle);
        set_threshold_for!(hands, profile.move_mouse, move_mouse);
    }
}

#[cfg(test)]
mod fist_tests {
    use super::*;

    fn hand(curled: bool) -> xr::HandJointLocations {
        let mut j: xr::HandJointLocations = unsafe { std::mem::zeroed() };
        for l in j.iter_mut() {
            l.location_flags = xr::SpaceLocationFlags::POSITION_VALID;
        }
        // each finger: 4 bones of 3 cm; straight along -z, or folded back on itself
        for (i, tip) in [(12usize, 15usize), (17, 20), (22, 25)] {
            let _ = tip;
            for k in 0..4 {
                let z = if curled && k >= 2 { -0.03 * (4 - k) as f32 + 0.0 } else { -0.03 * k as f32 };
                let y = if curled && k >= 2 { 0.03 * (k - 1) as f32 } else { 0.0 };
                j[i + k].pose.position = xr::Vector3f { x: 0.0, y, z };
            }
        }
        j
    }

    #[test]
    fn straight_fingers_are_open_and_folded_ones_are_a_fist() {
        let open = fist_curl(&hand(false)).unwrap();
        let fist = fist_curl(&hand(true)).unwrap();
        assert!(open < 0.1, "open {open}");
        assert!(fist > 0.5, "fist {fist}");
    }
}
