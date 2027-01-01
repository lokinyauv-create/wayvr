//! Where the wrist watch sits: the settings (size, wrist, side, offset, tilt) on top of either the standard
//! place or the place where it was hung by hand. Pure maths, no VR runtime needed. Created with Claude (AI).

use glam::{Affine3A, Mat3, Quat, Vec3, vec3};
use serde::{Deserialize, Serialize};

use crate::{common::LeftRight, config::GeneralConfig};

/// The standard place: left wrist, outer side (in the frame of the hand, metres)
pub const WATCH_POS: Vec3 = vec3(-0.03, -0.01, 0.125);
pub const WATCH_ROT: Quat = Quat::from_xyzw(-0.707_106_6, 0.000_796_361_8, 0.707_106_6, 0.0);
/// Metres per unit of the watch at size 1.0
pub const WATCH_SCALE: f32 = 0.115;

/// Hung further from the hand than this = let go by mistake (the settings are opened from the watch,
/// so it must never get lost)
pub const MAX_REACH: f32 = 0.6;
/// The whole size of the watch (setting x own resize), in units of `WATCH_SCALE`
const SCALE_LIMITS: (f32, f32) = (0.3, 3.0);

/// The place where the watch was hung by hand. Kept as if it was hung on the outer side of the left
/// wrist with every slider at zero, so the sliders and the wrist / side switches still work on top of it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WatchPlace {
	pub pos: [f32; 3],
	/// x, y, z, w
	pub rot: [f32; 4],
	/// own resize on top of the size setting (1.0 = as set there)
	pub scale: f32,
}

impl WatchPlace {
	/// Numbers that can be used (a settings file may be damaged or edited by hand)
	pub fn is_sane(&self) -> bool {
		let all_finite = self.pos.iter().chain(&self.rot).all(|v| v.is_finite()) && self.scale.is_finite();
		all_finite
			&& Vec3::from_array(self.pos).length() <= MAX_REACH * 2.0
			&& self.scale > 0.05
			&& self.scale < 20.0
			&& (Quat::from_array(self.rot).length() - 1.0).abs() < 0.1
	}
}

/// Everything that decides where the watch is
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WatchLook {
	pub scale: f32,
	pub right: bool,
	pub inner: bool,
	pub offset: Vec3,
	pub tilt_deg: f32,
	pub place: Option<WatchPlace>,
	pub locked: bool,
}

impl WatchLook {
	pub fn of(c: &GeneralConfig) -> Self {
		Self {
			scale: c.watch_scale,
			right: c.watch_right_hand,
			inner: c.watch_inner_side,
			offset: vec3(c.watch_offset_x, c.watch_offset_y, c.watch_offset_z),
			tilt_deg: c.watch_tilt_deg,
			place: c.watch_place.filter(WatchPlace::is_sane),
			locked: c.watch_locked,
		}
	}

	/// No setting was touched and nothing was hung by hand
	pub fn is_default(&self) -> bool {
		self.scale == 1.0
			&& !self.right
			&& !self.inner
			&& self.offset == Vec3::ZERO
			&& self.tilt_deg == 0.0
			&& self.place.is_none()
	}

	pub const fn hand(&self) -> LeftRight {
		if self.right { LeftRight::Right } else { LeftRight::Left }
	}

	fn base_scale(&self) -> f32 {
		self.scale.clamp(0.3, 2.0)
	}

	/// Turned to the other side of the wrist / mirrored to the other hand
	fn to_side(&self, mut pos: Vec3, mut rot: Quat) -> (Vec3, Quat) {
		if self.inner {
			let half_turn = Quat::from_rotation_z(std::f32::consts::PI);
			pos = half_turn * pos;
			rot = half_turn * rot;
		}
		if self.right {
			(pos, rot) = mirror(pos, rot);
		}
		(pos, rot)
	}

	/// The opposite of `to_side`
	fn from_side(&self, mut pos: Vec3, mut rot: Quat) -> (Vec3, Quat) {
		if self.right {
			(pos, rot) = mirror(pos, rot);
		}
		if self.inner {
			let half_turn = Quat::from_rotation_z(-std::f32::consts::PI);
			pos = half_turn * pos;
			rot = half_turn * rot;
		}
		(pos, rot)
	}

	/// The watch relative to the hand it sits on
	pub fn transform(&self) -> Affine3A {
		let (pos, rot, own_scale) = match self.place.filter(WatchPlace::is_sane) {
			Some(p) => (Vec3::from_array(p.pos), Quat::from_array(p.rot).normalize(), p.scale),
			None => (WATCH_POS, WATCH_ROT, 1.0),
		};
		let (pos, rot) = self.to_side(pos, rot);
		let scale = (self.base_scale() * own_scale).clamp(SCALE_LIMITS.0, SCALE_LIMITS.1);
		Affine3A::from_scale_rotation_translation(
			Vec3::splat(WATCH_SCALE * scale),
			(rot * Quat::from_rotation_x(self.tilt_deg.to_radians())).normalize(),
			pos + self.offset,
		)
	}

	/// The place that, with these same settings, puts the watch exactly at `t` (relative to the hand).
	/// None = too far from the hand or broken numbers: the watch must stay where it was.
	pub fn place_for(&self, t: &Affine3A) -> Option<WatchPlace> {
		if !t.is_finite() || t.matrix3.determinant().abs() < 1e-12 {
			return None;
		}
		let (scale, rot, pos) = t.to_scale_rotation_translation();
		if pos.length() > MAX_REACH {
			return None;
		}
		let rot = rot * Quat::from_rotation_x(-self.tilt_deg.to_radians());
		let (pos, rot) = self.from_side(pos - self.offset, rot);
		let own = (scale.x.abs() / WATCH_SCALE).clamp(SCALE_LIMITS.0, SCALE_LIMITS.1) / self.base_scale();
		let place = WatchPlace {
			pos: pos.to_array(),
			rot: rot.normalize().to_array(),
			scale: own,
		};
		place.is_sane().then_some(place)
	}
}

fn mirror(pos: Vec3, rot: Quat) -> (Vec3, Quat) {
	let m = Mat3::from_diagonal(vec3(-1.0, 1.0, 1.0));
	(m * pos, Quat::from_mat3(&(m * Mat3::from_quat(rot) * m)))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn look() -> WatchLook {
		WatchLook {
			scale: 1.0,
			right: false,
			inner: false,
			offset: Vec3::ZERO,
			tilt_deg: 0.0,
			place: None,
			locked: false,
		}
	}

	fn close(a: &Affine3A, b: &Affine3A) -> bool {
		a.abs_diff_eq(*b, 1e-5)
	}

	/// every combination of the switches and a few slider positions
	fn looks() -> Vec<WatchLook> {
		let mut v = vec![];
		for right in [false, true] {
			for inner in [false, true] {
				for scale in [0.6, 1.0, 1.25, 1.6] {
					for (offset, tilt_deg) in [
						(Vec3::ZERO, 0.0),
						(vec3(0.0, -0.035, 0.005), 5.0),
						(vec3(0.1, 0.1, -0.1), -90.0),
					] {
						v.push(WatchLook {
							scale,
							right,
							inner,
							offset,
							tilt_deg,
							..look()
						});
					}
				}
			}
		}
		v
	}

	fn hung() -> Vec<Affine3A> {
		vec![
			Affine3A::from_scale_rotation_translation(
				Vec3::splat(0.143),
				Quat::from_euler(glam::EulerRot::YXZ, 0.7, -1.1, 0.3),
				vec3(-0.08, 0.05, 0.2),
			),
			Affine3A::from_scale_rotation_translation(
				Vec3::splat(0.06),
				Quat::from_euler(glam::EulerRot::YXZ, -2.9, 0.4, 3.0),
				vec3(0.3, -0.2, 0.4),
			),
			Affine3A::from_scale_rotation_translation(Vec3::splat(0.3), Quat::IDENTITY, Vec3::ZERO),
		]
	}

	#[test]
	fn default_look_is_the_old_built_in_place() {
		let old = Affine3A::from_scale_rotation_translation(Vec3::ONE * 0.115, WATCH_ROT, WATCH_POS);
		assert!(look().is_default());
		assert!(close(&look().transform(), &old));
	}

	#[test]
	fn hung_by_hand_stays_exactly_there() {
		for l in looks() {
			for t in hung() {
				let place = l.place_for(&t).expect("a normal place is accepted");
				let back = WatchLook { place: Some(place), ..l }.transform();
				assert!(close(&back, &t), "{l:?}\n{t:?}\n{back:?}");
			}
		}
	}

	#[test]
	fn survives_saving_to_the_settings_file() {
		for l in looks() {
			for t in hung() {
				let text = serde_json::to_string(&l.place_for(&t)).unwrap();
				let place: Option<WatchPlace> = serde_json::from_str(&text).unwrap();
				assert!(close(&WatchLook { place, ..l }.transform(), &t));
			}
		}
	}

	#[test]
	fn sliders_still_move_a_hand_hung_watch() {
		let l = look();
		let t = hung()[0];
		let place = l.place_for(&t);
		let moved = WatchLook {
			place,
			offset: vec3(0.0, 0.02, 0.0),
			..l
		}
		.transform();
		assert!((moved.translation - t.translation - glam::vec3a(0.0, 0.02, 0.0)).length() < 1e-5);

		// a bigger size keeps the middle of the watch where it was hung
		let bigger = WatchLook { place, scale: 1.5, ..l }.transform();
		assert!((bigger.translation - t.translation).length() < 1e-5);
		assert!((bigger.matrix3.x_axis.length() / t.matrix3.x_axis.length() - 1.5).abs() < 1e-4);
	}

	#[test]
	fn other_wrist_is_a_mirror_image() {
		let l = look();
		let t = hung()[0];
		let place = l.place_for(&t);
		let left = WatchLook { place, ..l }.transform();
		let right = WatchLook { place, right: true, ..l }.transform();
		assert!((left.translation.x + right.translation.x).abs() < 1e-5);
		assert!((left.translation.y - right.translation.y).abs() < 1e-5);
		assert!((left.translation.z - right.translation.z).abs() < 1e-5);
		assert!(right.matrix3.determinant() > 0.0, "still a rotation, not a mirrored picture");
	}

	#[test]
	fn too_far_or_broken_is_refused() {
		let l = look();
		let far = Affine3A::from_scale_rotation_translation(Vec3::splat(0.1), Quat::IDENTITY, vec3(0.0, 0.0, 1.0));
		assert!(l.place_for(&far).is_none());
		assert!(l.place_for(&Affine3A::from_scale(Vec3::ZERO)).is_none());
		assert!(l.place_for(&Affine3A::from_translation(vec3(f32::NAN, 0.0, 0.0))).is_none());

		// a damaged settings file: back to the standard place instead of a lost watch
		for bad in [
			WatchPlace { pos: [f32::NAN; 3], rot: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
			WatchPlace { pos: [9.0, 0.0, 0.0], rot: [0.0, 0.0, 0.0, 1.0], scale: 1.0 },
			WatchPlace { pos: [0.0; 3], rot: [0.0; 4], scale: 1.0 },
			WatchPlace { pos: [0.0; 3], rot: [0.0, 0.0, 0.0, 1.0], scale: 0.0 },
		] {
			assert!(!bad.is_sane());
			assert!(close(&WatchLook { place: Some(bad), ..l }.transform(), &l.transform()));
		}
	}
}
