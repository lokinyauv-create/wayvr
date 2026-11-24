//! «Кімната»: own walls and furniture that glow when the headset, a controller or a tracker comes near.
//! Everything is kept in play-space coordinates (floor level y = 0) and saved to `room.json`.
//! When the play space is moved or recentred, `apply_correction` moves the saved things with it.
//!
//! Ideas only from SteamVR's chaperone proximity fade; the code is original.

use std::sync::{
	LazyLock, Mutex,
	atomic::{AtomicU64, Ordering},
};

use glam::{Affine3A, Vec3A};
use serde::{Deserialize, Serialize};

use crate::config_io;

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug)]
pub enum RoomKind {
	Wall,
	Box,
}

/// Icons offered in the list (file names in `assets/keyboard/room-*.svg` are `room-<name>.svg`)
pub const ICONS: &[(&str, &str)] = &[
	("wall", "Стіна"),
	("bed", "Ліжко"),
	("desk", "Стіл"),
	("wardrobe", "Шафа"),
	("computer", "Комп'ютер"),
	("other", "Інше"),
];

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RoomItem {
	pub id: u32,
	pub name: String,
	pub icon: String,
	pub kind: RoomKind,
	pub enabled: bool,
	/// brightest the grid gets, 0..1
	pub opacity: f32,
	/// metres: the grid starts to show closer than this
	pub distance: f32,
	/// origin on the floor: wall start / box centre. x axis = along the wall (box: world x)
	pub pose: Affine3A,
	/// wall: (length, height, 0); box: (width, height, depth)
	pub size: [f32; 3],
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RoomData {
	pub items: Vec<RoomItem>,
	pub next_id: u32,
	/// «show all / hide all» button on the watch
	pub show_all: bool,
	pub default_distance: f32,
	pub wall_height: f32,
	pub haptics: bool,
}

impl Default for RoomData {
	fn default() -> Self {
		Self {
			items: Vec::new(),
			next_id: 1,
			show_all: true,
			default_distance: 0.6,
			wall_height: 2.5,
			haptics: true,
		}
	}
}

/// A quad of an item: its pose relative to the item and its size in metres.
/// The quad faces +Z of `local`; walls are turned towards the viewer by the caller.
#[derive(Clone, Copy, Debug)]
pub struct Face {
	pub local: Affine3A,
	pub width: f32,
	pub height: f32,
}

impl Face {
	/// Distance from a point (in the item's local frame) to this quad
	pub fn distance(&self, p: Vec3A) -> f32 {
		let q = self.local.inverse().transform_point3a(p);
		let cx = q.x.clamp(-self.width * 0.5, self.width * 0.5);
		let cy = q.y.clamp(-self.height * 0.5, self.height * 0.5);
		Vec3A::new(q.x - cx, q.y - cy, q.z).length()
	}
}

impl RoomItem {
	/// 1 face for a wall, 5 for a box (four sides and the top)
	pub fn faces(&self) -> Vec<Face> {
		let [w, h, d] = self.size;
		match self.kind {
			RoomKind::Wall => vec![Face {
				local: Affine3A::from_translation(glam::Vec3::new(w * 0.5, h * 0.5, 0.0)),
				width: w,
				height: h,
			}],
			RoomKind::Box => {
				use glam::{Quat, Vec3};
				let half = Vec3::new(w * 0.5, h * 0.5, d * 0.5);
				let q = |axis: Vec3, a: f32| Quat::from_axis_angle(axis, a);
				let pi2 = std::f32::consts::FRAC_PI_2;
				vec![
					// front (+z), back (-z), right (+x), left (-x), top (+y)
					Face {
						local: Affine3A::from_translation(Vec3::new(0.0, half.y, half.z)),
						width: w,
						height: h,
					},
					Face {
						local: Affine3A::from_rotation_translation(q(Vec3::Y, std::f32::consts::PI), Vec3::new(0.0, half.y, -half.z)),
						width: w,
						height: h,
					},
					Face {
						local: Affine3A::from_rotation_translation(q(Vec3::Y, pi2), Vec3::new(half.x, half.y, 0.0)),
						width: d,
						height: h,
					},
					Face {
						local: Affine3A::from_rotation_translation(q(Vec3::Y, -pi2), Vec3::new(-half.x, half.y, 0.0)),
						width: d,
						height: h,
					},
					Face {
						local: Affine3A::from_rotation_translation(q(Vec3::X, -pi2), Vec3::new(0.0, h, 0.0)),
						width: w,
						height: d,
					},
				]
			}
		}
	}

	/// Distance in metres from a world point to the surface of the item (0 inside a box)
	pub fn distance_to(&self, p: Vec3A) -> f32 {
		let q = self.pose.inverse().transform_point3a(p);
		let [w, h, d] = self.size;
		match self.kind {
			RoomKind::Wall => {
				let cx = q.x.clamp(0.0, w);
				let cy = q.y.clamp(0.0, h);
				Vec3A::new(q.x - cx, q.y - cy, q.z).length()
			}
			RoomKind::Box => {
				let c = Vec3A::new(q.x.clamp(-w * 0.5, w * 0.5), q.y.clamp(0.0, h), q.z.clamp(-d * 0.5, d * 0.5));
				(q - c).length()
			}
		}
	}
}

/// Closest of `points` to an item
pub fn nearest(item: &RoomItem, points: &[Vec3A]) -> f32 {
	points.iter().map(|p| item.distance_to(*p)).fold(f32::INFINITY, f32::min)
}

/// Brightness 0..1 of something at `dist` metres when the grid starts at `threshold`
pub fn glow(dist: f32, threshold: f32) -> f32 {
	if threshold <= 0.0 || dist >= threshold {
		return 0.0;
	}
	let t = 1.0 - dist / threshold;
	t * t * (3.0 - 2.0 * t) // smoothstep
}

// ---- shared store (the settings tab and the room overlays are in one process) ----

#[derive(Clone, Debug, PartialEq)]
pub enum RoomAction {
	None,
	/// hold the trigger and drag along the wall
	AddWall { name: String, icon: String },
	/// touch two opposite top corners
	AddBox { name: String, icon: String },
	/// the same, for an existing item (id)
	Redraw(u32),
}

static STORE: LazyLock<Mutex<RoomData>> = LazyLock::new(|| Mutex::new(load()));
static ACTION: Mutex<RoomAction> = Mutex::new(RoomAction::None);
static VERSION: AtomicU64 = AtomicU64::new(1);

fn path() -> std::path::PathBuf {
	config_io::get_config_root().join("room.json")
}

fn load() -> RoomData {
	std::fs::read_to_string(path())
		.ok()
		.and_then(|t| serde_json::from_str(&t).ok())
		.unwrap_or_default()
}

fn save(d: &RoomData) {
	if let Ok(t) = serde_json::to_string_pretty(d) {
		let tmp = path().with_extension("json.tmp");
		if std::fs::write(&tmp, t).is_ok() {
			let _ = std::fs::rename(&tmp, path());
		}
	}
}

pub fn version() -> u64 {
	VERSION.load(Ordering::Relaxed)
}

pub fn snapshot() -> RoomData {
	STORE.lock().unwrap().clone()
}

/// Edit the data; saves it and bumps the version
pub fn edit<R>(f: impl FnOnce(&mut RoomData) -> R) -> R {
	let mut g = STORE.lock().unwrap();
	let r = f(&mut g);
	save(&g);
	VERSION.fetch_add(1, Ordering::Relaxed);
	r
}

pub fn set_action(a: RoomAction) {
	*ACTION.lock().unwrap() = a;
}

pub fn action() -> RoomAction {
	ACTION.lock().unwrap().clone()
}

/// The play space moved: `correction` maps old coordinates to new ones
/// Positions of the trackers (play space), filled by the backends every frame
static TRACKERS: Mutex<Vec<Vec3A>> = Mutex::new(Vec::new());

pub fn set_tracker_points(points: Vec<Vec3A>) {
	*TRACKERS.lock().unwrap() = points;
}

pub fn tracker_points() -> Vec<Vec3A> {
	TRACKERS.lock().unwrap().clone()
}

pub fn apply_correction(correction: &Affine3A) {
	edit(|d| {
		for it in &mut d.items {
			it.pose = *correction * it.pose;
		}
	});
}

/// A new item; the pose / size come from the drawing
pub fn add_item(kind: RoomKind, name: String, icon: String, pose: Affine3A, size: [f32; 3]) -> u32 {
	edit(|d| {
		let id = d.next_id;
		d.next_id += 1;
		d.items.push(RoomItem {
			id,
			name,
			icon,
			kind,
			enabled: true,
			opacity: 0.8,
			distance: d.default_distance,
			pose,
			size,
		});
		id
	})
}

#[cfg(test)]
mod tests {
	use super::*;
	use glam::Vec3;

	fn wall() -> RoomItem {
		RoomItem {
			id: 1,
			name: "w".into(),
			icon: "wall".into(),
			kind: RoomKind::Wall,
			enabled: true,
			opacity: 1.0,
			distance: 0.6,
			pose: Affine3A::from_translation(Vec3::new(1.0, 0.0, 2.0)),
			size: [4.0, 2.5, 0.0],
		}
	}

	#[test]
	fn wall_distance() {
		let w = wall();
		assert!((w.distance_to(Vec3A::new(3.0, 1.0, 2.5)) - 0.5).abs() < 1e-5); // in front
		assert!((w.distance_to(Vec3A::new(3.0, 1.0, 1.0)) - 1.0).abs() < 1e-5); // behind
		assert!((w.distance_to(Vec3A::new(6.0, 1.0, 2.0)) - 1.0).abs() < 1e-5); // beyond the end
		assert!((w.distance_to(Vec3A::new(3.0, 3.5, 2.0)) - 1.0).abs() < 1e-5); // above
		assert!(w.distance_to(Vec3A::new(2.0, 1.0, 2.0)) < 1e-5); // on it
	}

	#[test]
	fn rotated_wall_distance() {
		let mut w = wall();
		w.pose = Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2), Vec3::ZERO);
		// the wall now runs along -z from the origin (x axis turned by 90° about y)
		assert!((w.distance_to(Vec3A::new(0.5, 1.0, -2.0)) - 0.5).abs() < 1e-4);
	}

	#[test]
	fn box_distance() {
		let b = RoomItem {
			kind: RoomKind::Box,
			size: [2.0, 0.6, 1.0],
			pose: Affine3A::IDENTITY,
			..wall()
		};
		assert!((b.distance_to(Vec3A::new(2.0, 0.3, 0.0)) - 1.0).abs() < 1e-5);
		assert!((b.distance_to(Vec3A::new(0.0, 1.1, 0.0)) - 0.5).abs() < 1e-5);
		assert!(b.distance_to(Vec3A::new(0.0, 0.3, 0.0)) < 1e-5); // inside
		assert!((b.distance_to(Vec3A::new(2.0, 1.2, 1.5)) - (1.0f32 + 0.36 + 1.0).sqrt()).abs() < 1e-4);
	}

	#[test]
	fn faces_count_and_glow() {
		assert_eq!(wall().faces().len(), 1);
		let b = RoomItem { kind: RoomKind::Box, size: [1.0, 1.0, 1.0], ..wall() };
		assert_eq!(b.faces().len(), 5);
		assert_eq!(glow(1.0, 0.6), 0.0);
		assert!((glow(0.0, 0.6) - 1.0).abs() < 1e-6);
		assert!(glow(0.3, 0.6) > 0.4 && glow(0.3, 0.6) < 0.6);
	}

	#[test]
	fn correction_moves_items() {
		let mut d = RoomData::default();
		d.items.push(wall());
		let c = Affine3A::from_translation(Vec3::new(0.0, 0.0, 1.0));
		for it in &mut d.items {
			it.pose = c * it.pose;
		}
		assert!((d.items[0].pose.translation.z - 3.0).abs() < 1e-6);
	}
}
