use glam::{Affine3A, Vec3A};
use slotmap::new_key_type;
use std::sync::Arc;

use crate::windowing::window::scalar_scale;

pub mod backend;
pub mod magnet;
pub mod manager;
pub mod set;
pub mod window;

new_key_type! {
    pub struct OverlayID;
}

#[derive(Clone, Debug)]
pub enum OverlaySelector {
    Id(OverlayID),
    Name(Arc<str>),
    Nothing,
}

pub const PIXELS_TO_METERS: f32 = 1. / 2000.;

pub const Z_ORDER_TOAST: u32 = 71;
pub const Z_ORDER_HELP: u32 = 70;
pub const Z_ORDER_LINES: u32 = 69;
pub const Z_ORDER_WATCH: u32 = 68;
pub const Z_ORDER_ANCHOR: u32 = 67;
pub const Z_ORDER_DEFAULT: u32 = 0;
pub const Z_ORDER_DASHBOARD: u32 = Z_ORDER_DEFAULT;

/// The frame of the head with only its turn (yaw) and position (height) kept: no pitch, no roll.
/// World-fixed overlays are placed in this frame, so tilting the head never moves them.
pub fn yaw_frame(hmd: Affine3A) -> Affine3A {
    let fwd = -hmd.z_axis; // where the head looks
    let mut h = Vec3A::new(fwd.x, 0.0, fwd.z);
    if h.length() < 0.2 {
        // looking (almost) straight up or down: the top of the head points the way she faces
        let up = if fwd.y < 0.0 { hmd.y_axis } else { -hmd.y_axis };
        h = Vec3A::new(up.x, 0.0, up.z);
    }
    if h.length() < 1e-4 {
        h = Vec3A::NEG_Z;
    }
    let z = -h.normalize();
    let x = Vec3A::Y.cross(z).normalize();
    Affine3A::from_cols(x, Vec3A::Y, z, hmd.translation)
}

/// Like `yaw_frame`, but with the up/down look (pitch) of the head kept; still no roll.
/// Used once, at the moment something is placed where she looks.
pub fn gaze_frame(hmd: Affine3A) -> Affine3A {
    let fwd = -hmd.z_axis;
    if fwd.x.hypot(fwd.z) < 0.2 {
        return yaw_frame(hmd); // looking straight up/down: no stable turn
    }
    let z = -fwd.normalize();
    let x = Vec3A::Y.cross(z).normalize();
    let y = z.cross(x).normalize();
    Affine3A::from_cols(x, y, z, hmd.translation)
}

/// She hid a window and shows it again: may it simply stay where it was? Yes, unless she walked away from
/// there or it would now be behind her back (then it has to come to her).
pub fn still_there(head_then: &Affine3A, head_now: &Affine3A, window: &Affine3A) -> bool {
    const WALKED_AWAY: f32 = 1.2;
    const BEHIND_DEG: f32 = 100.0;

    // how far from "straight ahead" the window is, 0..180 degrees
    let aside = |head: &Affine3A| {
        let to_window = (window.translation - head.translation).normalize_or_zero();
        let ahead = -yaw_frame(*head).z_axis;
        ahead.dot(to_window).clamp(-1.0, 1.0).acos().to_degrees()
    };
    let now = aside(head_now);
    (head_now.translation - head_then.translation).length() < WALKED_AWAY
        && (now < BEHIND_DEG || now < aside(head_then) + 30.0)
}

pub fn snap_upright(transform: Affine3A, up_dir: Vec3A) -> Affine3A {
    if transform.x_axis.dot(up_dir).abs() < 0.2 {
        let scale = scalar_scale(&transform);
        let col_z = transform.z_axis.normalize();
        let col_y = up_dir;
        let col_x = col_y.cross(col_z);
        let col_y = col_z.cross(col_x).normalize();
        let col_x = col_x.normalize();

        Affine3A::from_cols(
            col_x * scale,
            col_y * scale,
            col_z * scale,
            transform.translation,
        )
    } else {
        transform
    }
}

pub fn overlay_scale_from_extent(size: [u32; 2]) -> (f32, f32) {
    const RELATIVE_SIZE: f32 = 1440.0; // sqrt(1920 * 1080)

    let w = size[0].max(1) as f32;
    let h = size[1].max(1) as f32;

    ((w * h).sqrt() / RELATIVE_SIZE, w / 1920.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat3A, Quat};

    fn head(yaw: f32, pitch: f32, roll: f32) -> Affine3A {
        let q = Quat::from_rotation_y(yaw.to_radians())
            * Quat::from_rotation_x(pitch.to_radians())
            * Quat::from_rotation_z(roll.to_radians());
        Affine3A::from_rotation_translation(q, glam::Vec3::new(1.0, 1.6, 2.0))
    }

    fn close(a: &Affine3A, b: &Affine3A) -> bool {
        a.abs_diff_eq(*b, 1e-4)
    }

    /// Where a world-fixed overlay lands (e.g. a monitor 1.4 m ahead, a keyboard below)
    fn placed(hmd: Affine3A) -> [Affine3A; 2] {
        let screen = Affine3A::from_translation(glam::Vec3::new(0.0, 0.0, -1.4));
        let kbd = Affine3A::from_rotation_translation(
            Quat::from_rotation_x(-35f32.to_radians()),
            glam::Vec3::new(0.0, -0.5, -0.55),
        );
        [yaw_frame(hmd) * screen, yaw_frame(hmd) * kbd]
    }

    #[test]
    fn tilting_the_head_does_not_move_overlays() {
        for yaw in [0.0, 40.0, -135.0, 170.0] {
            let base = placed(head(yaw, 0.0, 0.0));
            for (pitch, roll) in [(0.0, 30.0), (0.0, -30.0), (25.0, 0.0), (-40.0, 30.0), (20.0, 45.0)] {
                let tilted = placed(head(yaw, pitch, roll));
                assert!(close(&base[0], &tilted[0]), "screen differs: yaw {yaw} pitch {pitch} roll {roll}");
                assert!(close(&base[1], &tilted[1]), "keyboard differs: yaw {yaw} pitch {pitch} roll {roll}");
            }
        }
    }

    #[test]
    fn gaze_frame_keeps_pitch_but_not_roll() {
        let a = gaze_frame(head(40.0, 25.0, 0.0));
        let b = gaze_frame(head(40.0, 25.0, 30.0));
        assert!(close(&a, &b));
        // looking up 25 degrees: the frame's forward points up by 25 degrees
        assert!(((-a.z_axis).y - 25f32.to_radians().sin()).abs() < 1e-4);
        // and it differs from the level frame
        assert!(!close(&a, &yaw_frame(head(40.0, 25.0, 0.0))));
    }

    #[test]
    fn a_hidden_window_comes_back_to_its_place_unless_she_left() {
        // the monitor is 2 m in front of the desk; she looks down-left at the watch to press the button
        let desk = head(0.0, 0.0, 0.0);
        let at_watch = head(50.0, -45.0, 10.0);
        let monitor = Affine3A::from_translation(glam::Vec3::new(1.0, 1.6, 0.0));
        assert!(still_there(&desk, &desk, &monitor));
        assert!(still_there(&desk, &at_watch, &monitor));
        assert!(still_there(&at_watch, &at_watch, &monitor));

        // turned her back to it, or walked to the other side of the room
        assert!(!still_there(&desk, &head(180.0, 0.0, 0.0), &monitor));
        let mut away = desk;
        away.translation.x += 2.0;
        assert!(!still_there(&desk, &away, &monitor));

        // a second monitor that was at her side (or behind) all the time stays there
        let aside = Affine3A::from_translation(glam::Vec3::new(3.0, 1.6, 2.5));
        assert!(still_there(&at_watch, &at_watch, &aside));
        assert!(still_there(&desk, &head(15.0, 0.0, 0.0), &aside));
        // broken numbers do not lose the window
        assert!(!still_there(&desk, &Affine3A::from_translation(glam::Vec3::NAN), &monitor));
    }

    #[test]
    fn frame_is_upright_and_faces_the_way_she_looks() {
        let f = yaw_frame(head(40.0, 30.0, 30.0));
        assert!(f.y_axis.abs_diff_eq(Vec3A::Y, 1e-5));
        let want = Mat3A::from_rotation_y(40f32.to_radians()) * Vec3A::NEG_Z;
        assert!((-f.z_axis).abs_diff_eq(want, 1e-4));
        // looking straight down with a roll still gives a valid frame
        let down = yaw_frame(head(40.0, -90.0, 30.0));
        assert!(down.is_finite() && down.y_axis.abs_diff_eq(Vec3A::Y, 1e-5));
    }
}
