//! «Кімната»: pure maths of drawing a box in the air and of dragging its faces by handles.
//! No clock, no GPU, no controllers: everything is testable on the desk.
//!
//! A box item has its origin at the centre of the bottom face; its local axes are x (width), y (height, up)
//! and z (depth), so the box occupies x in [-w/2, w/2], y in [0, h], z in [-d/2, d/2] of its own frame.

use glam::{Affine3A, Vec3, Vec3A};
use serde::{Deserialize, Serialize};

/// the thinnest a box may get, metres
pub const MIN_SIZE: f32 = 0.05;

/// Which point of the item the first touch means («від якої точки предмета тягну»)
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
pub enum Anchor {
	/// the first touch is the bottom of the thing
	#[default]
	Bottom,
	/// the first touch is the vertical middle of the thing
	Center,
	/// the first touch is the top of the thing
	Top,
	/// both touches are on the top of the thing and it reaches down to the floor (the simple menu).
	/// Only while drawing: the finished thing is saved with `Bottom`
	Floor,
}

impl Anchor {
	pub const ALL: [Anchor; 3] = [Anchor::Bottom, Anchor::Center, Anchor::Top];

	pub fn title(self) -> &'static str {
		match self {
			Anchor::Bottom => "Низ",
			Anchor::Center => "Центр",
			Anchor::Top => "Верх",
			Anchor::Floor => "До підлоги",
		}
	}

	/// the next one in the cycle Низ -> Центр -> Верх -> Низ
	pub fn next(self) -> Anchor {
		match self {
			Anchor::Bottom => Anchor::Center,
			Anchor::Center => Anchor::Top,
			Anchor::Top | Anchor::Floor => Anchor::Bottom,
		}
	}
}

/// Vertical placement of a box drawn by two touches, from the heights (y, metres) of the first and the
/// second touch. Returns `(pose_y, height)`: the height of the bottom face and the height of the box.
/// There is NO floor snap and NO upper limit: the box stands exactly where the hands put it.
pub fn box_vertical(anchor: Anchor, y_first: f32, y_second: f32) -> (f32, f32) {
	let d = (y_second - y_first).abs();
	match anchor {
		Anchor::Bottom => (y_first.min(y_second), d.max(MIN_SIZE)),
		Anchor::Center => {
			let h = (2.0 * d).max(MIN_SIZE);
			(y_first - h * 0.5, h)
		}
		Anchor::Top => {
			let h = d.max(MIN_SIZE);
			(y_first - h, h)
		}
		Anchor::Floor => (0.0, y_first.max(y_second).max(MIN_SIZE)),
	}
}

/// A face of a box that has a handle
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub enum Handle {
	PosX,
	NegX,
	PosY,
	NegY,
	PosZ,
	NegZ,
}

impl Handle {
	pub const ALL: [Handle; 6] = [Handle::PosX, Handle::NegX, Handle::PosY, Handle::NegY, Handle::PosZ, Handle::NegZ];

	/// (axis 0..3 = x, y, z; true = the + side)
	fn axis(self) -> (usize, bool) {
		match self {
			Handle::PosX => (0, true),
			Handle::NegX => (0, false),
			Handle::PosY => (1, true),
			Handle::NegY => (1, false),
			Handle::PosZ => (2, true),
			Handle::NegZ => (2, false),
		}
	}
}

/// local range [lo, hi] of the box on each axis
fn ranges(size: [f32; 3]) -> [(f32, f32); 3] {
	[(-size[0] * 0.5, size[0] * 0.5), (0.0, size[1]), (-size[2] * 0.5, size[2] * 0.5)]
}

/// Where the handle of a face is, in the world: the centre of that face
pub fn handle_world(pose: Affine3A, size: [f32; 3], h: Handle) -> Vec3A {
	let r = ranges(size);
	let mut p = [(r[0].0 + r[0].1) * 0.5, (r[1].0 + r[1].1) * 0.5, (r[2].0 + r[2].1) * 0.5];
	let (a, plus) = h.axis();
	p[a] = if plus { r[a].1 } else { r[a].0 };
	pose.transform_point3a(Vec3A::new(p[0], p[1], p[2]))
}

/// Drag one face: the face goes to the projection of the hand on the axis of the face, the opposite face
/// stays where it is. The pose may be turned (yaw); no limits except `MIN_SIZE`.
/// Returns `(new_pose, new_size)`.
pub fn drag_face(pose: Affine3A, size: [f32; 3], face: Handle, hand_world: Vec3A) -> (Affine3A, [f32; 3]) {
	let local = pose.inverse().transform_point3a(hand_world);
	let l = [local.x, local.y, local.z];
	let mut r = ranges(size);
	let (a, plus) = face.axis();
	if plus {
		r[a].1 = l[a].max(r[a].0 + MIN_SIZE);
	} else {
		r[a].0 = l[a].min(r[a].1 - MIN_SIZE);
	}
	let new_size = [r[0].1 - r[0].0, r[1].1 - r[1].0, r[2].1 - r[2].0];
	// the origin stays at the centre of x and z, and at the bottom of y
	let shift = Vec3::new((r[0].0 + r[0].1) * 0.5, r[1].0, (r[2].0 + r[2].1) * 0.5);
	(pose * Affine3A::from_translation(shift), new_size)
}

/// One step back of an edit: the geometry an item had before
pub type GeomStep = (u32, Affine3A, [f32; 3]);

/// Undo stack of the geometry edits of items (the corner chain has its own history)
#[derive(Default, Debug)]
pub struct GeomHistory {
	steps: Vec<GeomStep>,
}

impl GeomHistory {
	pub const MAX: usize = 100;

	pub const fn new() -> Self {
		Self { steps: Vec::new() }
	}

	/// remember the geometry an item had BEFORE a change
	pub fn push(&mut self, id: u32, pose: Affine3A, size: [f32; 3]) {
		self.steps.push((id, pose, size));
		if self.steps.len() > Self::MAX {
			self.steps.remove(0);
		}
	}

	pub fn pop(&mut self) -> Option<GeomStep> {
		self.steps.pop()
	}

	pub fn clear(&mut self) {
		self.steps.clear();
	}

	pub fn len(&self) -> usize {
		self.steps.len()
	}

	pub fn is_empty(&self) -> bool {
		self.steps.is_empty()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use glam::Quat;

	fn approx(a: f32, b: f32) -> bool {
		(a - b).abs() < 1e-4
	}

	fn at(x: f32, y: f32, z: f32) -> Affine3A {
		Affine3A::from_translation(Vec3::new(x, y, z))
	}

	#[test]
	fn a_box_drawn_by_its_top_reaches_the_floor() {
		assert_eq!(box_vertical(Anchor::Floor, 0.7, 0.75), (0.0, 0.75));
		assert_eq!(box_vertical(Anchor::Floor, 2.0, 1.9), (0.0, 2.0));
		assert_eq!(box_vertical(Anchor::Floor, -0.1, 0.0), (0.0, MIN_SIZE));
	}

	#[test]
	fn bottom_up_and_down() {
		assert_eq!(box_vertical(Anchor::Bottom, 1.0, 3.0), (1.0, 2.0));
		assert_eq!(box_vertical(Anchor::Bottom, 3.0, 1.0), (1.0, 2.0));
	}

	#[test]
	fn center_up_and_down() {
		let (y, h) = box_vertical(Anchor::Center, 1.0, 3.0);
		assert!(approx(y, -1.0) && approx(h, 4.0));
		let (y, h) = box_vertical(Anchor::Center, 3.0, 1.0);
		assert!(approx(y, 1.0) && approx(h, 4.0));
	}

	#[test]
	fn top_up_and_down() {
		// the first touch is the top, the thing hangs down by the hand distance
		let (y, h) = box_vertical(Anchor::Top, 1.0, 3.0);
		assert!(approx(y, -1.0) && approx(h, 2.0));
		let (y, h) = box_vertical(Anchor::Top, 3.0, 1.0);
		assert!(approx(y, 1.0) && approx(h, 2.0));
	}

	#[test]
	fn minimum_height() {
		let (y, h) = box_vertical(Anchor::Bottom, 2.0, 2.0);
		assert!(approx(y, 2.0) && approx(h, MIN_SIZE));
		let (y, h) = box_vertical(Anchor::Center, 2.0, 2.0);
		assert!(approx(y, 2.0 - MIN_SIZE * 0.5) && approx(h, MIN_SIZE));
		let (y, h) = box_vertical(Anchor::Top, 2.0, 2.0);
		assert!(approx(y, 2.0 - MIN_SIZE) && approx(h, MIN_SIZE));
	}

	#[test]
	fn no_floor_snap_and_no_upper_clamp() {
		// a thing under the floor level stays where it is put
		let (y, h) = box_vertical(Anchor::Bottom, -1.0, -0.5);
		assert!(approx(y, -1.0) && approx(h, 0.5));
		// 50 m is not cut
		let (y, h) = box_vertical(Anchor::Bottom, 0.0, 50.0);
		assert!(approx(y, 0.0) && approx(h, 50.0));
		let (y, h) = box_vertical(Anchor::Center, 25.0, 50.0);
		assert!(approx(y, 0.0) && approx(h, 50.0));
		// floating in the air: not dragged to the floor
		let (y, _) = box_vertical(Anchor::Bottom, 0.8, 1.2);
		assert!(approx(y, 0.8));
	}

	#[test]
	fn anchor_cycle() {
		assert_eq!(Anchor::Bottom.next().next().next(), Anchor::Bottom);
		assert_eq!(Anchor::default(), Anchor::Bottom);
	}

	#[test]
	fn drag_pos_y_keeps_the_bottom() {
		let (p, s) = drag_face(at(1.0, 0.5, 2.0), [1.0, 2.0, 1.0], Handle::PosY, Vec3A::new(9.0, 3.5, 9.0));
		assert!(approx(s[1], 3.0) && approx(s[0], 1.0) && approx(s[2], 1.0));
		assert!(approx(p.translation.y, 0.5) && approx(p.translation.x, 1.0) && approx(p.translation.z, 2.0));
	}

	#[test]
	fn drag_neg_y_keeps_the_top() {
		// top at 0.5 + 2 = 2.5; pulled down to 0.0 -> the bottom moves, the top stays
		let (p, s) = drag_face(at(0.0, 0.5, 0.0), [1.0, 2.0, 1.0], Handle::NegY, Vec3A::new(0.0, 0.0, 0.0));
		assert!(approx(s[1], 2.5) && approx(p.translation.y, 0.0));
		assert!(approx(p.translation.y + s[1], 2.5));
		// pulled up above the old bottom: smaller
		let (p, s) = drag_face(at(0.0, 0.5, 0.0), [1.0, 2.0, 1.0], Handle::NegY, Vec3A::new(0.0, 1.5, 0.0));
		assert!(approx(s[1], 1.0) && approx(p.translation.y, 1.5));
	}

	#[test]
	fn drag_pos_x_keeps_the_far_face() {
		// the -x face stays at x = -0.5; the hand puts the +x face at 1.5 -> width 2, centre 0.5
		let (p, s) = drag_face(Affine3A::IDENTITY, [1.0, 2.0, 1.0], Handle::PosX, Vec3A::new(1.5, 7.0, 7.0));
		assert!(approx(s[0], 2.0) && approx(p.translation.x, 0.5));
		assert!(approx(s[1], 2.0) && approx(p.translation.y, 0.0));
	}

	#[test]
	fn drag_minimum_size() {
		// the hand crosses the opposite face: the box keeps 5 cm, the opposite face stays
		let (p, s) = drag_face(Affine3A::IDENTITY, [1.0, 2.0, 1.0], Handle::NegX, Vec3A::new(0.7, 0.0, 0.0));
		assert!(approx(s[0], MIN_SIZE));
		assert!(approx(p.translation.x + s[0] * 0.5, 0.5)); // the +x face is still at 0.5
		let (_, s) = drag_face(Affine3A::IDENTITY, [1.0, 2.0, 1.0], Handle::PosY, Vec3A::new(0.0, -5.0, 0.0));
		assert!(approx(s[1], MIN_SIZE));
	}

	#[test]
	fn drag_with_yaw() {
		// yaw 90 deg about Y turns local +X into world -Z
		let pose = Affine3A::from_rotation_translation(Quat::from_rotation_y(std::f32::consts::FRAC_PI_2), Vec3::new(1.0, 0.0, 1.0));
		let (p, s) = drag_face(pose, [1.0, 2.0, 1.0], Handle::PosX, Vec3A::new(1.0, 0.0, -0.5));
		// local x of the hand = 1.5 -> width 2.0, centre moves 0.5 along local +X = world -Z
		assert!(approx(s[0], 2.0));
		assert!(approx(p.translation.x, 1.0) && approx(p.translation.z, 0.5));
		// the box is still turned the same way
		assert!((p.matrix3.x_axis - pose.matrix3.x_axis).length() < 1e-5);
		// the -x face (world z = 1.5) did not move
		let far = p.transform_point3a(Vec3A::new(-s[0] * 0.5, 1.0, 0.0));
		assert!(approx(far.z, 1.5) && approx(far.x, 1.0));
	}

	#[test]
	fn drag_huge() {
		let (_, s) = drag_face(Affine3A::IDENTITY, [1.0, 1.0, 1.0], Handle::PosY, Vec3A::new(0.0, 50.0, 0.0));
		assert!(approx(s[1], 50.0));
	}

	#[test]
	fn handles_sit_in_the_face_centres() {
		let pose = at(1.0, 0.5, 2.0);
		let size = [2.0, 1.0, 4.0];
		let top = handle_world(pose, size, Handle::PosY);
		assert!(approx(top.x, 1.0) && approx(top.y, 1.5) && approx(top.z, 2.0));
		let bottom = handle_world(pose, size, Handle::NegY);
		assert!(approx(bottom.y, 0.5));
		let px = handle_world(pose, size, Handle::PosX);
		assert!(approx(px.x, 2.0) && approx(px.y, 1.0) && approx(px.z, 2.0));
		let nz = handle_world(pose, size, Handle::NegZ);
		assert!(approx(nz.z, 0.0));
	}

	#[test]
	fn history_is_a_stack() {
		let mut h = GeomHistory::new();
		assert!(h.pop().is_none());
		h.push(1, Affine3A::IDENTITY, [1.0, 1.0, 1.0]);
		h.push(2, Affine3A::IDENTITY, [2.0, 2.0, 2.0]);
		assert_eq!(h.pop().map(|s| s.0), Some(2));
		assert_eq!(h.pop().map(|s| s.0), Some(1));
		assert!(h.is_empty());
		for i in 0..(GeomHistory::MAX as u32 + 20) {
			h.push(i, Affine3A::IDENTITY, [1.0; 3]);
		}
		assert_eq!(h.len(), GeomHistory::MAX);
	}
}
