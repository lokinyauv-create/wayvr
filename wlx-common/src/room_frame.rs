//! «Кімната»: where the room stands in the real world.
//!
//! The things of the room are kept in the ROOM frame (floor y = 0) and are never rewritten when the play
//! space moves. Per runtime one matrix says where that frame is in the raw tracking space (the space of the
//! base stations). The play space («stage») may be dragged, turned or reset, or the program may be restarted
//! in the middle of it: the room is always found again from the raw space.
//!
//! Before 2026-12-30 every move of the play space was added to the saved things; a restart while the space
//! was moved lost the way back, and the room ended 8.67 m above the floor.
//!
//! Pure maths and one shared matrix; created with Claude (AI).

use std::sync::{
	Mutex,
	atomic::{AtomicU64, Ordering},
};

use glam::{Affine3A, Quat, Vec3, Vec3A};

use crate::room::{RoomData, RoomKind, SOURCE_CHAIN};

/// room -> the play space of this moment
static VIEW: Mutex<Affine3A> = Mutex::new(Affine3A::IDENTITY);
static VIEW_VERSION: AtomicU64 = AtomicU64::new(1);

pub fn view() -> Affine3A {
	*VIEW.lock().unwrap()
}

/// changes whenever `view` changes
pub fn view_version() -> u64 {
	VIEW_VERSION.load(Ordering::Relaxed)
}

pub fn set_view(v: Affine3A) {
	let mut g = VIEW.lock().unwrap();
	if *g != v {
		*g = v;
		VIEW_VERSION.fetch_add(1, Ordering::Relaxed);
	}
}

/// room -> play space. `offset`: play space -> raw; `frame`: room -> raw
pub fn view_of(offset: &Affine3A, frame: &Affine3A) -> Affine3A {
	offset.inverse() * *frame
}

/// a frame that can be used: finite and not scaled
pub fn sane(m: &Affine3A) -> bool {
	m.is_finite() && (m.matrix3.determinant() - 1.0).abs() < 0.01
}

/// The room stands level: only the turn around the vertical axis is kept
pub fn level(m: &Affine3A) -> Affine3A {
	let x = m.transform_vector3(Vec3::X);
	Affine3A::from_rotation_translation(Quat::from_rotation_y((-x.z).atan2(x.x)), m.translation.into())
}

/// Rooms saved before the frames existed may hang in the air: walls are always drawn from the floor, so the
/// height of the hand-drawn walls is exactly how far everything has drifted up. Returns that height.
pub fn lower_to_floor(d: &mut RoomData) -> Option<f32> {
	let mut ys: Vec<f32> = d
		.items
		.iter()
		.filter(|i| i.kind == RoomKind::Wall && !crate::room_things::is_opening(i) && (i.source.is_none() || i.source.as_deref() == Some(SOURCE_CHAIN)))
		.map(|i| i.pose.translation.y)
		.collect();
	if ys.is_empty() {
		return None;
	}
	ys.sort_by(f32::total_cmp);
	let y = ys[ys.len() / 2];
	if y.abs() < 0.02 || !y.is_finite() {
		return None;
	}
	for i in &mut d.items {
		// the chain walls are rebuilt on the floor anyway
		if i.source.as_deref() != Some(SOURCE_CHAIN) {
			i.pose.translation -= Vec3A::new(0.0, y, 0.0);
		}
	}
	Some(y)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_moved_space_does_not_move_the_room() {
		let frame = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.4), Vec3::new(1.0, 0.26, -2.0));
		let corner = Vec3::new(2.0, 0.0, 1.0);
		let real = frame.transform_point3(corner);
		for i in 0..200 {
			let f = i as f32;
			let offset = Affine3A::from_rotation_translation(Quat::from_rotation_y(f * 0.3), Vec3::new(f * 0.1, f * 0.05, -f * 0.2));
			let shown = view_of(&offset, &frame).transform_point3(corner);
			assert!(offset.transform_point3(shown).distance(real) < 1e-3);
		}
	}

	#[test]
	fn level_keeps_only_the_turn() {
		let m = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.7) * Quat::from_rotation_x(0.05), Vec3::new(1.0, 2.0, 3.0));
		let l = level(&m);
		assert!((l.transform_vector3(Vec3::Y) - Vec3::Y).length() < 1e-5);
		assert!((l.transform_vector3(Vec3::X) - Quat::from_rotation_y(0.7) * Vec3::X).length() < 1e-3);
		assert_eq!(l.translation, m.translation);
	}
}
