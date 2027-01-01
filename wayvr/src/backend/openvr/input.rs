use std::{array, fs::File, io::Write, time::Duration};

use anyhow::bail;
use glam::{Affine3A, Quat, Vec3};
use ovr_overlay::{
    TrackedDeviceIndex,
    input::{ActionHandle, ActionSetHandle, ActiveActionSet, InputManager, InputValueHandle},
    overlay::OverlayManager,
    sys::{
        ETrackedControllerRole, ETrackedDeviceClass, ETrackedDeviceProperty,
        ETrackingUniverseOrigin,
    },
    system::SystemManager,
};
use wlx_common::config_io;

use crate::{
    backend::input::{Haptics, TrackedDevice, TrackedDeviceRole},
    state::AppState,
};

use super::helpers::{Affine3AConvert, OVRError};

const SET_DEFAULT: &str = "/actions/default";
const INPUT_SOURCES: [&str; 2] = ["/user/hand/left", "/user/hand/right"];
const PATH_POSES: [&str; 2] = [
    "/actions/default/in/LeftHand",
    "/actions/default/in/RightHand",
];
const PATH_HAPTICS: [&str; 2] = [
    "/actions/default/out/HapticsLeft",
    "/actions/default/out/HapticsRight",
];

const PATH_ALT_CLICK: &str = "/actions/default/in/AltClick";
const PATH_CLICK_MODIFIER_MIDDLE: &str = "/actions/default/in/ClickModifierMiddle";
const PATH_CLICK_MODIFIER_RIGHT: &str = "/actions/default/in/ClickModifierRight";
const PATH_CLICK: &str = "/actions/default/in/Click";
const PATH_GRAB: &str = "/actions/default/in/Grab";
const PATH_MOVE_MOUSE: &str = "/actions/default/in/MoveMouse";
const PATH_SCROLL: &str = "/actions/default/in/Scroll";
const PATH_SHOW_HIDE: &str = "/actions/default/in/ShowHide";
const PATH_SPACE_DRAG: &str = "/actions/default/in/SpaceDrag";
const PATH_SPACE_ROTATE: &str = "/actions/default/in/SpaceRotate";
const PATH_SPACE_RESET: &str = "/actions/default/in/SpaceReset";
const PATH_TOGGLE_DASHBOARD: &str = "/actions/default/in/ToggleDashboard";

const INPUT_ANY: InputValueHandle = InputValueHandle(ovr_overlay::sys::k_ulInvalidInputValueHandle);

pub(super) struct OpenVrInputSource {
    hands: [OpenVrHandSource; 2],
    /// device indices of the generic trackers (for the room grid)
    tracker_idx: Vec<usize>,
    set_hnd: ActionSetHandle,
    click_hnd: ActionHandle,
    grab_hnd: ActionHandle,
    scroll_hnd: ActionHandle,
    alt_click_hnd: ActionHandle,
    show_hide_hnd: ActionHandle,
    toggle_dashboard_hnd: ActionHandle,
    space_drag_hnd: ActionHandle,
    space_rotate_hnd: ActionHandle,
    space_reset_hnd: ActionHandle,
    click_modifier_right_hnd: ActionHandle,
    click_modifier_middle_hnd: ActionHandle,
    move_mouse_hnd: ActionHandle,
}

pub(super) struct OpenVrHandSource {
    has_pose: bool,
    device: Option<TrackedDeviceIndex>,
    input_hnd: InputValueHandle,
    pose_hnd: ActionHandle,
    haptics_hnd: ActionHandle,
}

impl OpenVrInputSource {
    pub fn new(input: &mut InputManager) -> Result<Self, OVRError> {
        let set_hnd = input.get_action_set_handle(SET_DEFAULT)?;

        let click_hnd = input.get_action_handle(PATH_CLICK)?;
        let grab_hnd = input.get_action_handle(PATH_GRAB)?;
        let scroll_hnd = input.get_action_handle(PATH_SCROLL)?;
        let alt_click_hnd = input.get_action_handle(PATH_ALT_CLICK)?;
        let show_hide_hnd = input.get_action_handle(PATH_SHOW_HIDE)?;
        let toggle_dashboard_hnd = input.get_action_handle(PATH_TOGGLE_DASHBOARD)?;
        let space_drag_hnd = input.get_action_handle(PATH_SPACE_DRAG)?;
        let space_rotate_hnd = input.get_action_handle(PATH_SPACE_ROTATE)?;
        let space_reset_hnd = input.get_action_handle(PATH_SPACE_RESET)?;
        let click_modifier_right_hnd = input.get_action_handle(PATH_CLICK_MODIFIER_RIGHT)?;
        let click_modifier_middle_hnd = input.get_action_handle(PATH_CLICK_MODIFIER_MIDDLE)?;
        let move_mouse_hnd = input.get_action_handle(PATH_MOVE_MOUSE)?;

        let input_hnd: Vec<InputValueHandle> = INPUT_SOURCES
            .iter()
            .map(|path| Ok((input.get_input_source_handle(path))?))
            .collect::<Result<_, OVRError>>()?;

        let pose_hnd: Vec<ActionHandle> = PATH_POSES
            .iter()
            .map(|path| Ok((input.get_action_handle(path))?))
            .collect::<Result<_, OVRError>>()?;

        let haptics_hnd: Vec<ActionHandle> = PATH_HAPTICS
            .iter()
            .map(|path| Ok((input.get_action_handle(path))?))
            .collect::<Result<_, OVRError>>()?;

        let hands: [OpenVrHandSource; 2] = array::from_fn(|i| OpenVrHandSource {
            has_pose: false,
            device: None,
            input_hnd: input_hnd[i],
            pose_hnd: pose_hnd[i],
            haptics_hnd: haptics_hnd[i],
        });

        Ok(Self {
            hands,
            tracker_idx: Vec::new(),
            set_hnd,
            click_hnd,
            grab_hnd,
            scroll_hnd,
            alt_click_hnd,
            show_hide_hnd,
            toggle_dashboard_hnd,
            space_drag_hnd,
            space_rotate_hnd,
            space_reset_hnd,
            click_modifier_right_hnd,
            click_modifier_middle_hnd,
            move_mouse_hnd,
        })
    }

    pub fn haptics(&mut self, input: &mut InputManager, hand: usize, haptics: &Haptics) {
        let action_handle = self.hands[hand].haptics_hnd;
        let _ = input.trigger_haptic_vibration_action(
            action_handle,
            0.0,
            Duration::from_secs_f32(haptics.duration),
            haptics.frequency,
            haptics.intensity,
            INPUT_ANY,
        );
    }

    pub fn update(
        &mut self,
        universe: ETrackingUniverseOrigin,
        input: &mut InputManager,
        overlay: &mut OverlayManager,
        system: &mut SystemManager,
        app: &mut AppState,
    ) {
        let should_block_input_left = crate::backend::input::wants_block_game_input(app, 0);
        let should_block_input_right = crate::backend::input::wants_block_game_input(app, 1);

        let aas_left = ActiveActionSet(ovr_overlay::sys::VRActiveActionSet_t {
            ulActionSet: self.set_hnd.0,
            ulRestrictedToDevice: self.hands[0].input_hnd.0,
            ulSecondaryActionSet: 0,
            unPadding: 0,
            // the range between 0x01000000 and 0x01FFFFFF overrides game action sets as long as
            // global input from overlays is enabled in SteamVR developer settings
            // (taken from https://github.com/ValveSoftware/openvr/issues/1236)
            nPriority: if should_block_input_left {
                0x0100_0000
            } else {
                0x0
            },
        });

        let aas_right = ActiveActionSet(ovr_overlay::sys::VRActiveActionSet_t {
            ulActionSet: self.set_hnd.0,
            ulRestrictedToDevice: self.hands[1].input_hnd.0,
            ulSecondaryActionSet: 0,
            unPadding: 0,
            nPriority: if should_block_input_right {
                0x0100_0000
            } else {
                0x0
            },
        });

        let _ = input.update_actions(&mut [aas_left, aas_right]);

        let devices = system.get_device_to_absolute_tracking_pose(universe.clone(), 0.005);
        if devices[0].bPoseIsValid {
            app.input_state.hmd = devices[0].mDeviceToAbsoluteTracking.to_affine();
        }

        wlx_common::room::set_tracker_points(
            self.tracker_idx
                .iter()
                .filter_map(|i| devices.get(*i))
                .filter(|d| d.bPoseIsValid)
                .map(|d| d.mDeviceToAbsoluteTracking.to_affine().translation)
                .collect(),
        );

        // same smoothing as in openxr/input.rs
        let lerp_factor = (!app.input_state.should_disable_lerp()).then(|| {
            (app.delta_time * 100.0 * app.session.config.pointer_lerp_factor).clamp(0.1, 1.0)
        });

        for i in 0..2 {
            let hand = &mut self.hands[i];
            let app_hand = &mut app.input_state.pointers[i];

            if let Some(device) = hand.device.filter(|_| !overlay.is_dashboard_visible()) {
                app_hand.raw_pose = devices[device.0 as usize]
                    .mDeviceToAbsoluteTracking
                    .to_affine();
                app_hand.tracked = devices[device.0 as usize].bPoseIsValid;
                app_hand.pos_seen = app_hand.tracked
                    && devices[device.0 as usize].eTrackingResult == ovr_overlay::sys::ETrackingResult::TrackingResult_Running_OK;
            } else {
                app_hand.tracked = false;
                app_hand.pos_seen = false;
            }

            let had_pose = std::mem::replace(&mut hand.has_pose, false);

            let _ = input
                .get_pose_action_data_relative_to_now(
                    hand.pose_hnd,
                    universe.clone(),
                    0.005,
                    INPUT_ANY,
                )
                .map(|pose| {
                    let new_pose = pose.0.pose.mDeviceToAbsoluteTracking.to_affine();
                    hand.has_pose = pose.0.bActive && pose.0.pose.bPoseIsValid;
                    app_hand.pose = match lerp_factor {
                        // no gliding in from the place where tracking was lost
                        Some(factor) if had_pose && hand.has_pose => {
                            smooth_pose(&app_hand.pose, new_pose, factor)
                        }
                        _ => new_pose,
                    };
                });

            app_hand.now.click = input
                .get_digital_action_data(self.click_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.grab = input
                .get_digital_action_data(self.grab_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.alt_click = input
                .get_digital_action_data(self.alt_click_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.show_hide = input
                .get_digital_action_data(self.show_hide_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.toggle_dashboard = input
                .get_digital_action_data(self.toggle_dashboard_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.space_drag = input
                .get_digital_action_data(self.space_drag_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.space_rotate = input
                .get_digital_action_data(self.space_rotate_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.space_reset = input
                .get_digital_action_data(self.space_reset_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.click_modifier_right = input
                .get_digital_action_data(self.click_modifier_right_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.click_modifier_middle = input
                .get_digital_action_data(self.click_modifier_middle_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            app_hand.now.move_mouse = input
                .get_digital_action_data(self.move_mouse_hnd, hand.input_hnd)
                .is_ok_and(|x| x.0.bState);

            let scroll = input
                .get_analog_action_data(self.scroll_hnd, hand.input_hnd)
                .map_or((0.0, 0.0), |x| (x.0.x, x.0.y));
            app_hand.now.scroll_x = scroll.0;
            app_hand.now.scroll_y = scroll.1;
        }
    }

    pub fn update_devices(&mut self, system: &mut SystemManager, app: &mut AppState) -> bool {
        let old_sig = crate::backend::input::device_signature(&app.input_state.devices);
        app.input_state.devices.clear();
        self.tracker_idx.clear();
        for idx in 0..TrackedDeviceIndex::MAX {
            let device = TrackedDeviceIndex::new(idx as _).unwrap(); // safe
            if !system.is_tracked_device_connected(device) {
                continue;
            }

            let class = system.get_tracked_device_class(device);

            let role = match class {
                ETrackedDeviceClass::TrackedDeviceClass_HMD => TrackedDeviceRole::Hmd,
                ETrackedDeviceClass::TrackedDeviceClass_Controller => {
                    let role = system.get_controller_role_for_tracked_device_index(device);
                    match role {
                        ETrackedControllerRole::TrackedControllerRole_LeftHand => {
                            self.hands[0].device = Some(device);
                            TrackedDeviceRole::LeftHand
                        }
                        ETrackedControllerRole::TrackedControllerRole_RightHand => {
                            self.hands[1].device = Some(device);
                            TrackedDeviceRole::RightHand
                        }
                        // a controller that is neither hand (a second pair): listed with its battery
                        _ => TrackedDeviceRole::Tracker,
                    }
                }
                ETrackedDeviceClass::TrackedDeviceClass_GenericTracker => {
                    self.tracker_idx.push(idx as usize);
                    TrackedDeviceRole::Tracker
                }
                _ => continue,
            };

            let is_controller = class == ETrackedDeviceClass::TrackedDeviceClass_Controller;
            if let Some(device) = get_tracked_device(system, device, role, is_controller) {
                app.input_state.devices.push(device);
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

fn get_tracked_device(
    system: &mut SystemManager,
    index: TrackedDeviceIndex,
    role: TrackedDeviceRole,
    is_controller: bool,
) -> Option<TrackedDevice> {
    let mut role = role;
    let serial: Option<String> = system
        .get_tracked_device_property(index, ETrackedDeviceProperty::Prop_SerialNumber_String)
        .ok();
    let mut set = 0;
    if role == TrackedDeviceRole::Tracker && is_controller {
        // not an active hand: a second pair of controllers gets its own hand icon and number
        (role, set) = crate::backend::input::extra_device_role(serial.as_deref());
    } else if let Some((n, _)) = serial.as_deref().and_then(crate::backend::input::controller_set) {
        set = n;
    }
    let provides_battery = system
        .get_tracked_device_property(
            index,
            ETrackedDeviceProperty::Prop_DeviceProvidesBatteryStatus_Bool,
        )
        .unwrap_or(false);
    if !provides_battery {
        // don't show devices that don't have battery info
        return None;
    }

    let soc = system
        .get_tracked_device_property(
            index,
            ETrackedDeviceProperty::Prop_DeviceBatteryPercentage_Float,
        )
        .ok();

    let charging = if soc.is_some() {
        system
            .get_tracked_device_property(index, ETrackedDeviceProperty::Prop_DeviceIsCharging_Bool)
            .unwrap_or(false)
    } else {
        false
    };

    // TODO: cache this
    let is_alvr = system
        .get_tracked_device_property(
            index,
            ETrackedDeviceProperty::Prop_TrackingSystemName_String,
        )
        .is_ok_and(|x: String| x.contains("ALVR"));

    if is_alvr {
        // don't show ALVR's fake trackers on battery panel
        return None;
    }

    Some(TrackedDevice {
        soc,
        charging,
        role,
        set,
    })
}

pub fn set_action_manifest(input: &mut InputManager) -> anyhow::Result<()> {
    let action_path = config_io::get_config_root().join("actions.json");

    if let Err(e) = File::create(&action_path)
        .and_then(|mut f| f.write_all(include_bytes!("../../res/actions.json")))
    {
        log::warn!("Could not write action manifest: {e}");
    }

    let binding_path = config_io::get_config_root().join("actions_binding_knuckles.json");
    if !binding_path.is_file() {
        File::create(&binding_path)?
            .write_all(include_bytes!("../../res/actions_binding_knuckles.json"))?;
    }

    let binding_path = config_io::get_config_root().join("actions_binding_vive.json");
    if !binding_path.is_file() {
        File::create(&binding_path)?
            .write_all(include_bytes!("../../res/actions_binding_vive.json"))?;
    }

    let binding_path = config_io::get_config_root().join("actions_binding_oculus.json");
    if !binding_path.is_file() {
        File::create(&binding_path)?
            .write_all(include_bytes!("../../res/actions_binding_oculus.json"))?;
    }

    if let Err(e) = input.set_action_manifest(action_path.as_path()) {
        bail!("Failed to set action manifest: {e}");
    }
    Ok(())
}

fn smooth_pose(old: &Affine3A, new: Affine3A, factor: f32) -> Affine3A {
    let smooth = Affine3A::from_rotation_translation(
        Quat::from_affine3(old).lerp(Quat::from_affine3(&new), factor),
        Vec3::from(old.translation).lerp(new.translation.into(), factor),
    );
    // a broken old pose must not stay forever
    if smooth.is_finite() { smooth } else { new }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(yaw: f32, x: f32) -> Affine3A {
        Affine3A::from_rotation_translation(Quat::from_rotation_y(yaw), Vec3::new(x, 1.0, 0.0))
    }

    #[test]
    fn factor_one_is_the_raw_pose() {
        let new = pose(0.4, 0.3);
        assert!(smooth_pose(&pose(0.0, 0.0), new, 1.0).abs_diff_eq(new, 1e-5));
    }

    #[test]
    fn small_factor_damps_jitter_but_still_arrives() {
        let (old, new) = (pose(0.0, 0.0), pose(0.2, 0.1));
        let first = smooth_pose(&old, new, 0.25);
        assert!((first.translation.x - 0.025).abs() < 1e-5);
        assert!(!first.abs_diff_eq(new, 1e-3));

        let mut cur = old;
        for _ in 0..60 {
            cur = smooth_pose(&cur, new, 0.25);
        }
        assert!(cur.abs_diff_eq(new, 1e-4));
    }

    #[test]
    fn turns_the_short_way_round() {
        let half = smooth_pose(&pose(3.0, 0.0), pose(-3.0, 0.0), 0.5);
        assert!(half.abs_diff_eq(pose(std::f32::consts::PI, 0.0), 1e-4));
    }

    #[test]
    fn broken_pose_heals_with_the_next_good_one() {
        let good = pose(0.1, 0.2);
        let nan = Affine3A::from_translation(Vec3::NAN);
        assert_eq!(smooth_pose(&nan, good, 0.25), good);
    }
}
