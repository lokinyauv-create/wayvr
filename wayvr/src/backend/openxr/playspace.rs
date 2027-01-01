use std::sync::Mutex;
use std::time::{Duration, Instant};

use glam::{Affine3A, Mat3A, Quat, Vec3, Vec3A, vec3a};
use libmonado::{Monado, Pose, ReferenceSpaceType};
use wgui::{i18n::Translation, log::LogErr};
use wlx_common::overlays::ToastTopic;

use crate::{
    backend::{
        playspace_common::{self, SpaceGravity, SpaceGravityUpdateParams},
        task::PlayspaceTask,
    },
    state::{AppState, PlayspaceState, load_playspace_state, save_playspace_state},
    overlays::toast::Toast,
    windowing::manager::OverlayWindowManager,
};

use super::overlay::OpenXrOverlayData;

struct MoverData<T> {
    pose: Affine3A,
    hand: usize,
    hand_pose: T,
}

pub(super) struct PlayspaceMover {
    drag: Option<MoverData<Vec3A>>,
    rotate: Option<MoverData<Quat>>,
    gravity: SpaceGravity,
    playspace_state: PlayspaceState,
    /// "fix floor" was started with a button: the moment it happens (the controller is put on the floor first)
    fix_floor_at: Option<Instant>,
    /// the saved floor/center was put back into Monado after it started
    restored_saved: bool,
    offset_known: bool,
    offset_next_check: Instant,
    /// "Зона лише в грі" (settings): the space can be moved only while a chosen game runs
    gate: wlx_common::playspace_gate::Gate,
    gate_mtime: Option<std::time::SystemTime>,
    gate_next_check: Instant,
    /// None until the first check
    gate_allowed: Option<bool>,
    /// the chosen game that runs now
    gate_pid: Option<u32>,
}

impl PlayspaceMover {
    pub fn new() -> Self {
        log::info!("Monado: using space offset API");

        Self {
            drag: None,
            rotate: None,
            gravity: SpaceGravity::new(),
            playspace_state: load_playspace_state().unwrap_or_default(),
            fix_floor_at: None,
            restored_saved: false,
            offset_known: false,
            offset_next_check: Instant::now(),
            gate: wlx_common::playspace_gate::load(),
            gate_mtime: wlx_common::playspace_gate::mtime(),
            gate_next_check: Instant::now(),
            gate_allowed: None,
            gate_pid: None,
        }
    }

    /// Checks whether the space may be moved now: every 0.25 s while the game runs (one process, cheap),
    /// every 2 s while waiting for it (all processes). When the game has just closed the
    /// space is put back to the default place.
    fn gate_allows(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) -> bool {
        if Instant::now() >= self.gate_next_check {
            let mt = wlx_common::playspace_gate::mtime();
            if mt != self.gate_mtime {
                self.gate_mtime = mt;
                self.gate = wlx_common::playspace_gate::load();
            }
            self.gate_pid = if self.gate.enabled {
                wlx_common::playspace_gate::find_running(&self.gate.all_patterns(), self.gate_pid)
            } else {
                None
            };
            let allowed = !self.gate.enabled || self.gate_pid.is_some();
            self.gate_next_check = Instant::now()
                + Duration::from_millis(if self.gate_pid.is_some() { 250 } else { 2000 });
            if self.gate_allowed == Some(true) && !allowed {
                log::info!("Playspace: the game closed, space back to the default place");
                self.reset_offset(app, overlays);
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_raw_text("Гру закрито")),
                    Translation::from_raw_text("Зона повернута на стандартне місце"),
                )
                .with_timeout(3.0)
                .submit(app);
            }
            if self.gate_allowed != Some(allowed) {
                log::info!("Playspace: moving the space is {}", if allowed { "allowed" } else { "locked" });
            }
            self.gate_allowed = Some(allowed);
        }
        self.gate_allowed.unwrap_or(true)
    }

    pub fn handle_task(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        task: PlayspaceTask,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return; // monado not available
        };

        // Recenter is exempt: it is pressed deliberately (watch «Я тут»), the gate only guards drag/floor
        if matches!(task, PlayspaceTask::FixFloor) && !self.gate_allows(app, overlays) {
            return;
        }
        let Some(monado) = &mut app.monado_state else {
            return;
        };
        match task {
            PlayspaceTask::FixFloor => {
                self.fix_floor(app, overlays);
            }
            PlayspaceTask::Reset => {
                self.reset_offset(app, overlays);
            }
            PlayspaceTask::Recenter => {
                self.recenter(app, overlays);
            }
            PlayspaceTask::SaveCenter => {
                self.save_center(&mut monado.ipc);
            }
            PlayspaceTask::ResetCenter => {
                self.playspace_state.openxr_space_center = Affine3A::IDENTITY;
            }
        }
    }

    /// The play space when nobody has moved it (the saved floor / center)
    pub fn home(&self) -> Affine3A {
        self.playspace_state.openxr_space_center
    }

    /// Another program may move the space too: once a second Monado is asked where it really is.
    /// Call before the poses of the frame are compared with `offset_now`.
    pub fn refresh_offset(&mut self, app: &mut AppState) {
        if self.offset_known && (self.drag.is_some() || self.rotate.is_some() || Instant::now() < self.offset_next_check) {
            return;
        }
        let Some(monado) = &mut app.monado_state else { return };
        self.offset_known = true;
        self.offset_next_check = Instant::now() + Duration::from_secs(1);
        // the pretend headset of the tests cannot move the space: the test moves the poses and says by how much
        if let Ok(path) = std::env::var("WAYVR_ROOM_TEST") {
            let text = std::fs::read_to_string(path + ".offset").unwrap_or_default();
            let v: Vec<f32> = text.split_whitespace().filter_map(|n| n.parse().ok()).collect();
            if let [x, y, z, yaw] = v[..]
                && let Ok(mut g) = APPLIED.lock()
            {
                *g = Affine3A::from_rotation_translation(Quat::from_rotation_y(yaw), Vec3::new(x, y, z));
            }
            return;
        }
        if let Ok(cur) = monado.ipc.get_reference_space_offset(ReferenceSpaceType::Stage)
            && let Ok(mut g) = APPLIED.lock()
        {
            let cur = Affine3A::from_rotation_translation(Quat::from(cur.orientation).normalize(), cur.position.into());
            if !g.abs_diff_eq(cur, 1e-4) {
                *g = cur;
            }
        }
    }

    pub fn update(
        &mut self,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        app: &mut AppState,
    ) {
        // Monado forgets the floor when it restarts: put the saved one back once (only into a fresh,
        // untouched offset, so a moved space is never overwritten)
        if !self.restored_saved
            && let Some(monado) = &mut app.monado_state
        {
            self.restored_saved = true;
            let saved = self.playspace_state.openxr_space_center;
            if saved != Affine3A::IDENTITY
                && let Ok(cur) = monado.ipc.get_reference_space_offset(ReferenceSpaceType::Stage)
            {
                let untouched = cur.position.x.abs() < 1e-4
                    && cur.position.y.abs() < 1e-4
                    && cur.position.z.abs() < 1e-4;
                if untouched {
                    log::info!("Playspace: saved floor restored");
                    apply_offset(saved, &mut monado.ipc);
                }
            }
        }

        if !self.gate_allows(app, overlays) {
            self.drag = None;
            self.rotate = None;
            return;
        }

        // gravity on/off from a controller button
        for pointer in &app.input_state.pointers {
            if pointer.now.space_gravity && !pointer.before.space_gravity {
                let on = !app.session.config.space_gravity_enabled;
                app.session.config.space_gravity_enabled = on;
                log::info!("Space gravity: {on}");
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_raw_text(if on {
                        "Гравітація простору: увімкнено"
                    } else {
                        "Гравітація простору: вимкнено"
                    })),
                    Translation::from_raw_text(""),
                )
                .with_timeout(2.0)
                .submit(app);
                break;
            }
        }

        // fix the floor from a controller button: 5 s to put the controller on the floor
        for pointer in &app.input_state.pointers {
            if pointer.now.fix_floor && !pointer.before.fix_floor && self.fix_floor_at.is_none() {
                log::info!("Fix floor in 5 s");
                self.fix_floor_at = Some(Instant::now() + Duration::from_secs(5));
                Toast::new(
                    ToastTopic::System,
                    Some(Translation::from_raw_text("Підлога через 5 секунд")),
                    Translation::from_raw_text("Поклади контролер на підлогу"),
                )
                .with_timeout(4.0)
                .submit(app);
                break;
            }
        }
        if let Some(at) = self.fix_floor_at
            && Instant::now() >= at
        {
            self.fix_floor_at = None;
            self.fix_floor(app, overlays);
            Toast::new(
                ToastTopic::System,
                Some(Translation::from_raw_text("Підлогу виправлено і запам'ятовано")),
                Translation::from_raw_text(""),
            )
            .with_timeout(3.0)
            .submit(app);
        }

        let mut snap_degrees = 0.0;
        for pointer in &app.input_state.pointers {
            if pointer.now.snap_turn_left && !pointer.before.snap_turn_left {
                snap_degrees = -app.session.config.space_snap_turn_angle;
                break;
            }
            if pointer.now.snap_turn_right && !pointer.before.snap_turn_right {
                snap_degrees = app.session.config.space_snap_turn_angle;
                break;
            }
        }
        if snap_degrees != 0.0 {
            self.snap_turn(app, overlays, snap_degrees);
            return;
        }

        let Some(monado) = &mut app.monado_state else {
            return; // monado not available
        };

        for pointer in &app.input_state.pointers {
            if pointer.now.space_reset {
                if !pointer.before.space_reset {
                    log::info!("Space reset");
                    self.reset_offset(app, overlays);
                }
                return;
            }
        }

        if let Some(mut data) = self.rotate.take() {
            let pointer = &app.input_state.pointers[data.hand];
            if !pointer.now.space_rotate {
                log::info!("End space rotate");
                return;
            }

            let pose_quat = Quat::from_affine3(&data.pose).normalize();
            let new_hand = (pose_quat
                * Quat::from_affine3(&app.input_state.pointers[data.hand].raw_pose))
            .normalize();

            let dq = (pose_quat.conjugate() * (new_hand * data.hand_pose.conjugate()) * pose_quat)
                .normalize();
            let mut space_transform = if app.session.config.space_rotate_unlocked {
                Affine3A::from_quat(dq)
            } else {
                let rel_y = f32::atan2(
                    2.0 * dq.y.mul_add(dq.w, dq.x * dq.z),
                    2.0f32.mul_add(dq.w.mul_add(dq.w, dq.x * dq.x), -1.0),
                );

                Affine3A::from_rotation_y(rel_y)
            };
            let offset = (space_transform.transform_vector3a(app.input_state.hmd.translation)
                - app.input_state.hmd.translation)
                * -1.0;

            space_transform.translation = offset;

            let before_pose = data.pose;
            data.pose *= space_transform;
            data.pose.matrix3 = Mat3A::from_quat(Quat::from_affine3(&data.pose).normalize());
            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(overlays, &mut app.anchor, &before_pose, &data.pose);
            }
            data.hand_pose = new_hand;

            apply_offset(data.pose, &mut monado.ipc);
            self.rotate = Some(data);
        } else {
            // start space rotate
            for (i, pointer) in app.input_state.pointers.iter().enumerate() {
                if pointer.now.space_rotate {
                    let Ok(pose) = monado
                        .ipc
                        .get_reference_space_offset(ReferenceSpaceType::Stage)
                        .log_err("Could not get reference space offset.")
                        .map(|p| {
                            Affine3A::from_rotation_translation(
                                p.orientation.into(),
                                p.position.into(),
                            )
                        })
                    else {
                        return;
                    };

                    let hand_pose = Quat::from_affine3(&(pose * pointer.raw_pose)).normalize();
                    self.rotate = Some(MoverData {
                        pose,
                        hand: i,
                        hand_pose,
                    });
                    self.drag = None;
                    log::info!("Start space rotate");
                    return;
                }
            }
        }

        if let Some(mut data) = self.drag.take() {
            let new_hand = data
                .pose
                .transform_point3a(app.input_state.pointers[data.hand].raw_pose.translation);
            let relative_pos = if app.session.config.space_drag_unlocked {
                new_hand - data.hand_pose
            } else {
                vec3a(0., new_hand.y - data.hand_pose.y, 0.)
            } * app.session.config.space_drag_multiplier;
            let pointer = &app.input_state.pointers[data.hand];

            if !pointer.now.space_drag {
                self.gravity.mark_end_drag(
                    &app.session.config,
                    relative_pos,
                    data.pose.translation,
                    app.delta_time,
                );

                log::info!("End space drag");
                return;
            }

            if relative_pos.length_squared() > 1000.0 {
                log::warn!("Space drag too fast, ignoring");
                return;
            }

            let before_pose = data.pose;
            data.pose.translation += relative_pos;
            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(overlays, &mut app.anchor, &before_pose, &data.pose);
            }
            data.hand_pose = new_hand;

            apply_offset(data.pose, &mut monado.ipc);
            self.drag = Some(data);
        } else {
            // start space drag
            for (i, pointer) in app.input_state.pointers.iter().enumerate() {
                if pointer.now.space_drag {
                    let Ok(pose) = monado
                        .ipc
                        .get_reference_space_offset(ReferenceSpaceType::Stage)
                        .log_err("Could not get reference space offset.")
                        .map(|p| {
                            Affine3A::from_rotation_translation(
                                p.orientation.into(),
                                p.position.into(),
                            )
                        })
                    else {
                        return;
                    };

                    let hand_pos = pose.transform_point3a(pointer.raw_pose.translation);
                    self.drag = Some(MoverData {
                        pose,
                        hand: i,
                        hand_pose: hand_pos,
                    });
                    log::info!("Start space drag");
                    return;
                }
            }
        }

        if let Some(res) = self.gravity.update(SpaceGravityUpdateParams {
            dt: app.delta_time,
            dragging: self.drag.is_some(),
            config: &app.session.config,
            floor_height: app.session.config.space_gravity_floor_height,
        }) {
            let prev_playspace_pos = res.playspace_pos - res.playspace_pos_offset;
            let before_pose = Affine3A::from_translation(prev_playspace_pos.into());
            let after_pose = Affine3A::from_translation(res.playspace_pos.into());
            apply_offset(after_pose, &mut monado.ipc);

            if !app.session.config.space_drag_affects_world {
                playspace_common::shift_world(overlays, &mut app.anchor, &before_pose, &after_pose);
            }
        }
    }

    pub fn recenter(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by recenter");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by recenter");
            self.rotate = None;
        }

        let input = &app.input_state;
        let anchor = &mut app.anchor;

        let Ok(mut pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not recenter due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        let cur_rot: Quat = pose.orientation.into();
        let cur_pos: Vec3 = pose.position.into();

        let mut stage_offset = Affine3A::from_rotation_translation(cur_rot, cur_pos);

        let horiz_hmd_pos = Vec3::new(input.hmd.translation.x, 0.0, input.hmd.translation.z);

        let fwd = input.hmd.transform_vector3a(Vec3A::NEG_Z);
        let horiz_len_sq = fwd.x.mul_add(fwd.x, fwd.z * fwd.z);

        let hmd_yaw = if horiz_len_sq > f32::EPSILON {
            let yaw = (-fwd.x).atan2(-fwd.z);
            Quat::from_rotation_y(yaw)
        } else {
            Quat::IDENTITY
        };

        let recenter_offset = Affine3A::from_rotation_translation(hmd_yaw, horiz_hmd_pos);

        stage_offset *= recenter_offset;

        let (_, new_rot, new_pos) = stage_offset.to_scale_rotation_translation();

        pose.position = new_pos.into();

        if horiz_len_sq > f32::EPSILON {
            pose.orientation = new_rot.into();
        }

        log::info!(
            "Recenter: stage offset ({:.2} {:.2} {:.2}) -> ({:.2} {:.2} {:.2}), hmd at ({:.2} {:.2}) in the old space",
            before.translation.x, before.translation.y, before.translation.z,
            new_pos.x, new_pos.y, new_pos.z, horiz_hmd_pos.x, horiz_hmd_pos.z
        );
        // apply_offset also remembers it in APPLIED (offset_now), which the frame loop compares against
        apply_offset(
            Affine3A::from_rotation_translation(Quat::from(pose.orientation).normalize(), new_pos),
            &mut monado.ipc,
        );

        self.gravity.reset();

        if !app.session.config.space_drag_affects_world {
            let after =
                Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());
            playspace_common::shift_world(overlays, anchor, &before, &after);
        }
    }

    // Rotates the playspace around the headset by a fixed angle, so the user stays
    // put and the world turns. Negative degrees turn the user's view to the left.
    pub fn snap_turn(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
        degrees: f32,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        let Ok(pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not snap turn due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        let mut space_transform = Affine3A::from_rotation_y(degrees.to_radians());
        space_transform.translation = (space_transform
            .transform_vector3a(app.input_state.hmd.translation)
            - app.input_state.hmd.translation)
            * -1.0;

        let mut after = before * space_transform;
        after.matrix3 = Mat3A::from_quat(Quat::from_affine3(&after).normalize());

        log::info!("Snap turn {degrees} deg");
        apply_offset(after, &mut monado.ipc);

        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, &mut app.anchor, &before, &after);
        }
    }

    pub fn reset_offset(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by manual reset");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by manual reset");
            self.rotate = None;
        }

        let Ok(pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not reset offset due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        self.gravity.reset();
        let offset = self.playspace_state.openxr_space_center;
        apply_offset(offset, &mut monado.ipc);

        if !app.session.config.space_drag_affects_world {
            let after = offset;
            playspace_common::shift_world(overlays, &mut app.anchor, &before, &after);
        }
    }

    pub fn fix_floor(
        &mut self,
        app: &mut AppState,
        overlays: &mut OverlayWindowManager<OpenXrOverlayData>,
    ) {
        let Some(monado) = &mut app.monado_state else {
            return;
        };

        if self.drag.is_some() {
            log::info!("Space drag interrupted by fix floor");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by fix floor");
            self.rotate = None;
        }

        let input = &app.input_state;
        let anchor = &mut app.anchor;

        let Ok(mut pose) = monado
            .ipc
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not fix floor due to libmonado error: {e:?}"))
        else {
            return;
        };

        let before =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());

        let y1 = input.pointers[0].raw_pose.translation.y;
        let y2 = input.pointers[1].raw_pose.translation.y;
        let delta = y1.min(y2) - 0.05;

        pose.position.y += delta;

        self.playspace_state.openxr_space_center.translation.y = pose.position.y;
        // remembered: Monado forgets it with every restart
        let _ =
            save_playspace_state(&self.playspace_state).log_err("Could not save playspace state");

        let after =
            Affine3A::from_rotation_translation(pose.orientation.into(), pose.position.into());
        // (through `apply_offset`, or `offset_now` would keep the old floor)
        apply_offset(after, &mut monado.ipc);

        if !app.session.config.space_drag_affects_world {
            playspace_common::shift_world(overlays, anchor, &before, &after);
        }
    }

    pub fn save_center(&mut self, monado: &mut Monado) {
        if self.drag.is_some() {
            log::info!("Space drag interrupted by save center");
            self.drag = None;
        }
        if self.rotate.is_some() {
            log::info!("Space rotate interrupted by save center");
            self.rotate = None;
        }

        let Ok(pose) = monado
            .get_reference_space_offset(ReferenceSpaceType::Stage)
            .inspect_err(|e| log::warn!("Could not fix floor due to libmonado error: {e:?}"))
        else {
            return;
        };

        let cur_rot: Quat = pose.orientation.into();
        let cur_pos: Vec3 = pose.position.into();

        let stage_offset = Affine3A::from_rotation_translation(cur_rot, cur_pos);
        self.playspace_state.openxr_space_center = stage_offset;
        let _ =
            save_playspace_state(&self.playspace_state).log_err("Could not save playspace state");
    }
}

/// The space offset Monado has now, as far as we set it (see `offset_now`)
static APPLIED: Mutex<Affine3A> = Mutex::new(Affine3A::IDENTITY);

/// The stage offset in effect right now. The hands and the headset are located before the space is
/// moved in a frame, but the layers are put in the space after it: whatever follows a hand has to be
/// corrected by the change in between, or it trails behind by one step of the move (see `mod.rs`).
pub(super) fn offset_now() -> Affine3A {
    APPLIED.lock().map_or(Affine3A::IDENTITY, |g| *g)
}

fn apply_offset(transform: Affine3A, monado: &mut Monado) {
    if let Ok(mut g) = APPLIED.lock() {
        *g = transform;
    }
    let pose = Pose {
        position: transform.translation.into(),
        orientation: Quat::from_affine3(&transform).into(),
    };
    let _ = monado.set_reference_space_offset(ReferenceSpaceType::Stage, pose);
}
