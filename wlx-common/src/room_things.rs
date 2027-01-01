//! «Кімната»: doors and windows, copying and turning things, the quiet modes («Я сплю», «Я за столом»).
//! Pure maths and one small state that is never saved: after a restart the protection is always complete.
//! Created with Claude (AI).

use std::sync::Mutex;

use glam::{Affine3A, Mat3A, Vec3, Vec3A};

use crate::room::{RoomData, RoomItem, RoomKind};

// ---- doors and windows ----

pub fn is_opening_icon(icon: &str) -> bool {
	matches!(icon, "door" | "window")
}

/// a door or a window: a piece of a wall with a look of its own. It still warns: a door may be closed, a
/// window is made of glass
pub fn is_opening(i: &RoomItem) -> bool {
	i.kind == RoomKind::Wall && is_opening_icon(&i.icon)
}

/// doors, windows and small things have colours of their own
pub fn own_color(i: &RoomItem) -> Option<[f32; 3]> {
	if is_small(i) {
		return Some([1.0, 0.55, 0.15]);
	}
	is_opening(i).then_some(if i.icon == "door" { [0.35, 0.9, 0.5] } else { [0.35, 0.7, 1.0] })
}

/// a touch this far from a wall still means this wall
const WALL_REACH: f32 = 0.4;
/// smallest door / window
const OPENING_MIN: f32 = 0.25;

/// The place of a door (two upper corners are touched, it reaches the floor) or a window (two opposite corners)
/// in the nearest wall; without a wall there it stands alone between the touches. None = too small
pub fn opening(items: &[RoomItem], door: bool, a: Vec3A, b: Vec3A) -> Option<(Affine3A, [f32; 3])> {
	let (top, low) = (a.y.max(b.y), if door { 0.0 } else { a.y.min(b.y).max(0.0) });
	let h = top - low;
	if h < OPENING_MIN {
		return None;
	}
	let on_wall = items
		.iter()
		.filter(|i| i.kind == RoomKind::Wall && !is_opening(i))
		.filter_map(|w| {
			let inv = w.pose.inverse();
			let (p, q) = (inv.transform_point3a(a), inv.transform_point3a(b));
			let off = p.z.abs().max(q.z.abs());
			let (x0, x1) = (p.x.min(q.x).max(0.0), p.x.max(q.x).min(w.size[0]));
			(off < WALL_REACH && x1 - x0 >= OPENING_MIN).then(|| (off, w.pose, x0, x1))
		})
		.min_by(|a, b| a.0.total_cmp(&b.0));
	if let Some((_, pose, x0, x1)) = on_wall {
		let mut at = pose * Affine3A::from_translation(Vec3::new(x0, 0.0, 0.0));
		at.translation.y = low;
		return Some((at, [x1 - x0, h, 0.0]));
	}
	let (mut pose, size) = crate::room_chain::wall_pose([a.x, a.z], [b.x, b.z], h)?;
	pose.translation.y = low;
	(size[0] >= OPENING_MIN).then_some((pose, size))
}

/// Is this point of a wall inside a door or a window? The wall is not drawn there
pub fn in_opening(p: Vec3A, openings: &[(Affine3A, [f32; 3])]) -> bool {
	openings.iter().any(|(inv, s)| {
		let q = inv.transform_point3a(p);
		q.z.abs() < 0.12 && (0.0..=s[0]).contains(&q.x) && (0.0..=s[1]).contains(&q.y)
	})
}

// ---- things put down with one touch ----

/// a chair (touched on its seat) and a small thing on the floor need no corners
pub fn is_spot_icon(icon: &str) -> bool {
	matches!(icon, "chair" | "small")
}

pub fn is_small(i: &RoomItem) -> bool {
	i.kind == RoomKind::Box && i.icon == "small"
}

/// The place of such a thing from the one touch; None = the hand is not where such a thing can be
pub fn spot(icon: &str, p: Vec3A) -> Option<(Affine3A, [f32; 3])> {
	let size = match icon {
		"chair" if (0.25..1.2).contains(&p.y) => [0.5, p.y, 0.5],
		"small" if (-0.2..0.7).contains(&p.y) => [0.3, p.y.max(0.2), 0.3],
		_ => return None,
	};
	Some((Affine3A::from_translation(Vec3::new(p.x, 0.0, p.z)), size))
}

/// She sits on this chair: it must not shine at her
pub fn sat_on(i: &RoomItem, head: Vec3A) -> bool {
	i.kind == RoomKind::Box && i.icon == "chair" && floor_distance(i, &[head]) < 0.15
}

/// The nearest of the points measured along the floor only: eyes 1.6 m up still count as near to a toy
pub fn floor_distance(i: &RoomItem, points: &[Vec3A]) -> f32 {
	let y = i.pose.translation.y + i.size[1];
	points.iter().map(|p| i.distance_to(Vec3A::new(p.x, y, p.z))).fold(f32::INFINITY, f32::min)
}

// ---- copying, turning, carrying ----

/// A second one, standing beside the first
pub fn copy_item(d: &mut RoomData, id: u32) -> Option<u32> {
	let mut n = d.items.iter().find(|i| i.id == id && i.kind == RoomKind::Box)?.clone();
	let base = n.name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end().to_string();
	let base = if base.is_empty() { n.name.clone() } else { base };
	let free = (2..).find(|k| d.items.iter().all(|i| i.name != format!("{base} {k}")))?;
	n.name = format!("{base} {free}");
	n.id = d.next_id;
	n.source = None;
	n.pose *= Affine3A::from_translation(Vec3::new(n.size[0] + 0.1, 0.0, 0.0));
	d.next_id += 1;
	let id = n.id;
	d.items.push(n);
	Some(id)
}

/// turned about its own middle (the origin of a box is the middle of its floor side)
pub fn turned(pose: Affine3A, degrees: f32) -> Affine3A {
	Affine3A { matrix3: Mat3A::from_rotation_y(degrees.to_radians()) * pose.matrix3, translation: pose.translation }
}

fn yaw(m: &Affine3A) -> f32 {
	let x = m.matrix3.x_axis;
	(-x.z).atan2(x.x)
}

/// The smallest turn that makes the sides of a thing run along the nearest wall
pub fn along_wall(items: &[RoomItem], it: &RoomItem) -> Option<Affine3A> {
	let mid = it.pose.translation + Vec3A::Y * 0.1;
	let wall = items.iter().filter(|i| i.kind == RoomKind::Wall && !is_opening(i)).min_by(|a, b| a.distance_to(mid).total_cmp(&b.distance_to(mid)))?;
	let q = std::f32::consts::FRAC_PI_2;
	let d = yaw(&wall.pose) - yaw(&it.pose);
	Some(turned(it.pose, (d - (d / q).round() * q).to_degrees()))
}

/// carried by the hand from `from` to `to`: stays at its height and does not turn
pub fn carried(pose: Affine3A, from: Vec3A, to: Vec3A) -> Affine3A {
	let mut p = pose;
	p.translation += Vec3A::new(to.x - from.x, 0.0, to.z - from.z);
	p
}

// ---- quiet modes ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
	Sleep,
	Desk,
}

static REST: Mutex<Option<Rest>> = Mutex::new(None);

pub fn rest() -> Option<Rest> {
	*REST.lock().unwrap()
}

pub fn set_rest(r: Option<Rest>) {
	*REST.lock().unwrap() = r;
}

/// asleep: the rest of the room shows only when it is nearly touched
const SLEEP_REACH: f32 = 0.3;
/// the mode can be switched on this near to the bed / the desk
pub const REST_START: f32 = 1.0;
/// and goes off by itself when the head is farther than this
pub const REST_END: f32 = 1.3;

impl Rest {
	/// the things that do not warn in this mode
	pub fn quiet(self, i: &RoomItem) -> bool {
		i.kind == RoomKind::Box
			&& match self {
				Rest::Sleep => i.icon == "bed",
				Rest::Desk => matches!(i.icon.as_str(), "desk" | "computer" | "chair"),
			}
	}
	/// the things that hold the mode on
	fn holds(self, i: &RoomItem) -> bool {
		self.quiet(i) && i.icon != "chair"
	}
	/// how near a point has to come before a thing shows
	pub fn reach(self, distance: f32) -> f32 {
		if self == Rest::Sleep { distance.min(SLEEP_REACH) } else { distance }
	}
	/// from the head to the bed / the desk along the floor; None = it has not been drawn
	pub fn away(self, items: &[RoomItem], head: Vec3A) -> Option<f32> {
		items
			.iter()
			.filter(|i| self.holds(i))
			.map(|i| floor_distance(i, &[head]))
			.min_by(f32::total_cmp)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::room::nearest;

	fn thing(icon: &str, kind: RoomKind, pose: Affine3A, size: [f32; 3]) -> RoomItem {
		serde_json::from_value(serde_json::json!({"id": 1, "name": "Стіл", "icon": icon, "kind": kind, "enabled": true, "opacity": 0.8, "distance": 0.6, "pose": pose, "size": size})).unwrap()
	}

	fn slanted_wall() -> RoomItem {
		let (pose, size) = crate::room_chain::wall_pose([0.0, 0.0], [3.0, 1.0], 2.5).unwrap();
		thing("wall", RoomKind::Wall, pose, size)
	}

	#[test]
	fn a_door_sits_in_the_wall_and_reaches_the_floor() {
		let w = slanted_wall();
		// touched 5 cm in front of the wall
		let at = |x: f32, y: f32| w.pose.transform_point3a(Vec3A::new(x, y, 0.05));
		let (pose, size) = opening(&[w.clone()], true, at(1.9, 2.05), at(1.0, 2.0)).unwrap();
		assert!((size[0] - 0.9).abs() < 1e-3 && (size[1] - 2.05).abs() < 1e-3, "{size:?}");
		assert!(pose.translation.y.abs() < 1e-4);
		assert!(nearest(&w, &[pose.translation]) < 1e-3);
		let holes = [(pose.inverse(), size)];
		assert!(in_opening(w.pose.transform_point3a(Vec3A::new(1.5, 1.0, 0.0)), &holes));
		assert!(!in_opening(w.pose.transform_point3a(Vec3A::new(0.5, 1.0, 0.0)), &holes));
		assert!(!in_opening(w.pose.transform_point3a(Vec3A::new(1.5, 2.3, 0.0)), &holes));
	}

	#[test]
	fn a_window_keeps_its_height_and_a_dot_is_refused() {
		let w = slanted_wall();
		let at = |x: f32, y: f32| w.pose.transform_point3a(Vec3A::new(x, y, 0.0));
		let (pose, size) = opening(&[w.clone()], false, at(0.5, 2.0), at(1.7, 0.9)).unwrap();
		assert!((pose.translation.y - 0.9).abs() < 1e-3 && (size[1] - 1.1).abs() < 1e-3);
		assert!(opening(&[w.clone()], false, at(0.5, 2.0), at(0.55, 1.9)).is_none());
		// no wall near: it stands alone
		assert!(opening(&[], true, at(0.5, 2.0), at(1.5, 2.0)).is_some());
	}

	#[test]
	fn a_copy_stands_beside_with_a_name_of_its_own() {
		let mut d = RoomData { next_id: 7, ..RoomData::default() };
		d.items.push(thing("desk", RoomKind::Box, turned(Affine3A::IDENTITY, 30.0), [1.0, 0.7, 0.5]));
		assert_eq!(copy_item(&mut d, 1), Some(7));
		assert_eq!(copy_item(&mut d, 7), Some(8));
		assert_eq!(d.items[2].name, "Стіл 3");
		assert!((d.items[1].pose.translation.distance(d.items[0].pose.translation) - 1.1).abs() < 1e-3);
		assert_eq!(copy_item(&mut d, 99), None);
	}

	#[test]
	fn a_thing_turns_along_the_wall_by_the_smallest_turn() {
		let w = slanted_wall();
		let want = yaw(&w.pose);
		for start in [0.0, 50.0, 100.0, -170.0] {
			let it = thing("desk", RoomKind::Box, turned(Affine3A::from_translation(Vec3::new(1.0, 0.0, 1.5)), start), [1.0, 0.7, 0.5]);
			let p = along_wall(&[w.clone(), it.clone()], &it).unwrap();
			let k = (yaw(&p) - want) / std::f32::consts::FRAC_PI_2;
			assert!((k - k.round()).abs() < 1e-3, "{start}");
			assert!(it.pose.matrix3.x_axis.angle_between(p.matrix3.x_axis) < 0.79);
			assert!(p.translation.distance(it.pose.translation) < 1e-5);
		}
	}

	#[test]
	fn legs_fit_under_a_desk() {
		let mut d = thing("desk", RoomKind::Box, Affine3A::IDENTITY, [1.2, 0.75, 0.6]);
		let knee = Vec3A::new(0.0, 0.4, 0.0);
		assert_eq!(d.distance_to(knee), 0.0);
		d.legroom = true;
		assert!((d.distance_to(knee) - 0.23).abs() < 1e-3);
		// the drawn faces are the same body as the distance
		for f in d.faces() {
			let mid = f.local.translation;
			assert!(d.distance_to(mid) < 1e-4 && (0.62..=0.7501).contains(&mid.y), "{mid}");
		}
	}

	#[test]
	fn a_chair_and_a_toy_need_one_touch() {
		let (pose, size) = spot("chair", Vec3A::new(1.0, 0.48, 2.0)).unwrap();
		assert_eq!(size, [0.5, 0.48, 0.5]);
		let c = thing("chair", RoomKind::Box, pose, size);
		assert!(sat_on(&c, Vec3A::new(1.1, 1.2, 2.2)) && !sat_on(&c, Vec3A::new(1.8, 1.6, 2.0)));
		assert!(spot("chair", Vec3A::ZERO).is_none() && spot("small", Vec3A::Y).is_none());
		let (pose, size) = spot("small", Vec3A::new(0.0, 0.03, 0.0)).unwrap();
		let t = thing("small", RoomKind::Box, pose, size);
		assert!((floor_distance(&t, &[Vec3A::new(0.65, 1.7, 0.0)]) - 0.5).abs() < 1e-3);
	}

	#[test]
	fn quiet_things_and_the_way_to_them() {
		let bed = thing("bed", RoomKind::Box, Affine3A::from_translation(Vec3::new(2.0, 0.0, 0.0)), [1.0, 0.5, 2.0]);
		let wall = slanted_wall();
		assert!(Rest::Sleep.quiet(&bed) && !Rest::Desk.quiet(&bed) && !Rest::Sleep.quiet(&wall));
		assert_eq!(Rest::Sleep.away(&[bed.clone()], Vec3A::new(2.0, 0.8, 0.0)), Some(0.0));
		assert!((Rest::Sleep.away(&[bed.clone()], Vec3A::new(0.0, 1.7, 0.0)).unwrap() - 1.5).abs() < 1e-3);
		assert_eq!(Rest::Desk.away(&[bed], Vec3A::ZERO), None);
	}
}
