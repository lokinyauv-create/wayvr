//! Import of a room made in RUBY's program «Home Fortress Redactor» (Unity) into «Кімната».
//! Pure code: parses her `room.json` (Unity `JsonUtility` output) and returns our `RoomItem`s.
//!
//! Her format (see `RoomData.cs`, `RoomSaveManager.cs`, `WallDataTag.cs` in her repository):
//! - Unity is left-handed, Y up, Z forward; poses are LOCAL to the world pivot, metres.
//! - A wall / box block is a unit cube whose `scale` is its size: wall X = thickness, Y = height,
//!   Z = length; `position` is the CENTRE of the box; rotation is about Y only.
//! - Unknown top-level fields (floor / ceiling / nav / air blobs) are ignored.
//!
//! Conversion to the WayVR play space (right-handed, Y up): mirror Z, (x, y, z) -> (x, y, -z).
//! A Unity yaw of θ then becomes a yaw of -θ for boxes; a wall runs along the Unity direction
//! (sin θ, cos θ) which is (sin θ, -cos θ) here.

use std::collections::BTreeMap;

use glam::{Affine3A, Quat, Vec3};
use serde::Deserialize;

use crate::room::{Anchor, RoomItem, RoomKind, SOURCE_HF_IMPORT};

/// The newest file version we understand (her `RoomData.CurrentVersion`)
const MAX_VERSION: u32 = 1;
/// a wall bottom this close to the floor (y = 0) counts as standing on it
const FLOOR_TOL: f32 = 0.05;
/// walls shorter than this are dropped
const MIN_WALL_LEN: f32 = 0.02;

// ---- the file ----

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(default)]
struct V3 {
	x: f32,
	y: f32,
	z: f32,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(default)]
struct Q {
	x: f32,
	y: f32,
	z: f32,
	w: f32,
}

impl Default for Q {
	fn default() -> Self {
		Q { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }
	}
}

#[derive(Deserialize, Default)]
struct HfParam {
	#[serde(default)]
	key: String,
	#[serde(default)]
	value: String,
}

#[derive(Deserialize)]
struct HfBlock {
	#[serde(default, rename = "blockId")]
	block_id: String,
	#[serde(default)]
	position: V3,
	#[serde(default)]
	rotation: Q,
	/// missing scale = Unity's default of one
	#[serde(default = "one")]
	scale: V3,
	#[serde(default)]
	parameters: Vec<HfParam>,
}

fn one() -> V3 {
	V3 { x: 1.0, y: 1.0, z: 1.0 }
}

#[derive(Deserialize)]
struct HfRoom {
	#[serde(default)]
	version: u32,
	#[serde(default)]
	blocks: Vec<HfBlock>,
}

/// One window / door of a wall (`OpeningRect` in her code). Read and counted only; not drawn yet.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct HfOpening {
	/// centre along the wall's length, 0..1
	pub center_z: f32,
	/// centre along the wall's height, 0..1
	pub center_y: f32,
	pub width_m: f32,
	pub height_m: f32,
	/// 0 = window, 1 = door
	pub kind: i32,
	pub def_id: String,
}

/// `{"items":[...]}` is what her code writes; a bare array is accepted too (the golden samples have `[]`)
#[derive(Deserialize)]
#[serde(untagged)]
enum OpeningsPayload {
	Object { items: Vec<HfOpening> },
	List(Vec<HfOpening>),
}

pub fn parse_openings(json: &str) -> Result<Vec<HfOpening>, String> {
	match serde_json::from_str::<OpeningsPayload>(json) {
		Ok(OpeningsPayload::Object { items }) | Ok(OpeningsPayload::List(items)) => Ok(items),
		Err(e) => Err(e.to_string()),
	}
}

/// A parameter by name; `wall.openings` and `openings` are the same thing
fn param<'a>(b: &'a HfBlock, name: &str) -> Option<&'a str> {
	b.parameters
		.iter()
		.find(|p| p.key.rsplit('.').next().is_some_and(|k| k.eq_ignore_ascii_case(name)))
		.map(|p| p.value.as_str())
}

// ---- the result ----

#[derive(Default, Debug)]
pub struct ImportReport {
	/// ready items (ids are 0: `room::add_imported` gives the real ones)
	pub items: Vec<RoomItem>,
	pub walls: usize,
	pub boxes: usize,
	/// blocks that were not turned into items (game things, unknown ids, broken walls)
	pub skipped: usize,
	/// windows and doors found in the walls (counted, not drawn yet)
	pub openings: usize,
	/// (index into `items`, the openings of that wall); TODO: draw the holes in the wall grid
	pub wall_openings: Vec<(usize, Vec<HfOpening>)>,
	/// storeys (floor indexes) that the walls say they stand on
	pub storeys: Vec<i32>,
	pub warnings: Vec<String>,
}

impl ImportReport {
	/// A short text for a toast
	pub fn summary(&self) -> String {
		let mut s = format!("Стін: {}, речей: {}", self.walls, self.boxes);
		if self.skipped > 0 {
			s += &format!(", пропущено: {}", self.skipped);
		}
		if self.openings > 0 {
			s += &format!(", вікон/дверей: {} (поки не малюються)", self.openings);
		}
		if !self.warnings.is_empty() {
			s += &format!(". Попереджень: {}", self.warnings.len());
		}
		s
	}
}

// ---- conversion ----

/// what a block id becomes: (name, icon) for a box; `None` = a wall is handled apart
fn box_kind(id: &str) -> Option<(&'static str, &'static str)> {
	Some(match id {
		"column" => ("Тумба", "wardrobe"),
		"prllppd" => ("Ящик", "other"),
		"tablePedestal" => ("Стіл на ніжці", "desk"),
		"tableFourLeg" => ("Стіл на 4 ніжках", "desk"),
		"trunk" => ("Стовбур", "other"),
		"cup" => ("Чашка", "other"),
		_ => return None,
	})
}

/// game things of her program: they have no place in a room outline
fn is_game_thing(id: &str) -> bool {
	matches!(
		id,
		"gameNexus" | "gameSpawner" | "gameAirSpawner" | "gameBot" | "baseBlock" | "blockPortal" | "prllppdPortal" | "columnPortal" | "nexus" | "spawner"
	) || id.starts_with("game")
		|| id.ends_with("Portal")
}

/// Yaw of a Unity rotation in radians: the angle of its forward axis (+Z) seen from above
/// (positive turns +Z towards +X), and how upright its up axis is (1 = no tilt).
fn unity_yaw(q: Q) -> (f32, f32) {
	let q = Quat::from_xyzw(q.x, q.y, q.z, q.w);
	let q = if q.length_squared() > 1e-8 { q.normalize() } else { Quat::IDENTITY };
	let f = q * Vec3::Z;
	let up = q * Vec3::Y;
	(f.x.atan2(f.z), up.y)
}

/// Unity position -> play space
fn pos(p: V3) -> Vec3 {
	Vec3::new(p.x, p.y, -p.z)
}

/// Round a bottom height that is nearly the floor to exactly the floor
fn snap_floor(y: f32) -> f32 {
	if y.abs() < FLOOR_TOL { 0.0 } else { y }
}

/// Turn her `room.json` text into our items.
/// Errors only when the text is not her format at all (or newer than we know).
pub fn import_hf_room(json: &str) -> Result<ImportReport, String> {
	let room: HfRoom = serde_json::from_str(json).map_err(|e| format!("Не вдалося прочитати файл кімнати: {e}"))?;
	if room.version > MAX_VERSION {
		return Err(format!(
			"Файл кімнати новішої версії ({}), а я знаю до {MAX_VERSION}. Онови WayVR.",
			room.version
		));
	}

	let mut rep = ImportReport::default();
	// how many of each id there are, to number the names only when needed
	let mut totals: BTreeMap<&str, usize> = BTreeMap::new();
	for b in &room.blocks {
		*totals.entry(b.block_id.as_str()).or_default() += 1;
	}
	let mut seen: BTreeMap<String, usize> = BTreeMap::new();
	let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
	let (mut off_floor, mut tilted, mut no_scale, mut bad_openings) = (0usize, 0usize, 0usize, 0usize);
	let mut wall_n = 0usize;

	for b in &room.blocks {
		let id = b.block_id.as_str();
		let is_wall = id == "wall";
		let boxk = box_kind(id);
		if !is_wall && boxk.is_none() {
			rep.skipped += 1;
			if !is_game_thing(id) {
				*unknown.entry(id.to_string()).or_default() += 1;
			}
			continue;
		}

		let sc = if b.scale.x * b.scale.x + b.scale.y * b.scale.y + b.scale.z * b.scale.z > 1e-8 {
			b.scale
		} else {
			no_scale += 1;
			one()
		};
		let (yaw, upright) = unity_yaw(b.rotation);
		if upright < 0.99 {
			tilted += 1;
		}
		let centre = pos(b.position);
		let bottom = snap_floor(centre.y - sc.y.abs() * 0.5);
		if bottom != 0.0 {
			off_floor += 1;
		}

		if let Some(s) = param(b, "storey").and_then(|v| v.trim().parse::<i32>().ok())
			&& !rep.storeys.contains(&s)
		{
			rep.storeys.push(s);
		}

		if is_wall {
			let len = sc.z.abs();
			if len < MIN_WALL_LEN {
				rep.skipped += 1;
				rep.warnings.push("Стіна без довжини пропущена.".to_string());
				continue;
			}
			// the wall runs along its local Z; its A end (-Z) is our start
			let dir_unity = Vec3::new(yaw.sin(), 0.0, yaw.cos());
			let dir = Vec3::new(dir_unity.x, 0.0, -dir_unity.z);
			let start = Vec3::new(centre.x, bottom, centre.z) - dir * (len * 0.5);
			let our_yaw = (-dir.z).atan2(dir.x);
			wall_n += 1;
			rep.items.push(RoomItem {
				id: 0,
				name: format!("Стіна {wall_n}"),
				icon: "wall".into(),
				kind: RoomKind::Wall,
				enabled: true,
				opacity: 0.8,
				distance: 0.6,
				pose: Affine3A::from_rotation_translation(Quat::from_rotation_y(our_yaw), start),
				size: [len, sc.y.abs(), 0.0],
				source: Some(SOURCE_HF_IMPORT.to_string()),
				anchor: Anchor::Bottom,
				snap_to_floor: true,
				legroom: false,
				style: None,
				folder: None,
				order: 0,
			});
			rep.walls += 1;
			if let Some(text) = param(b, "openings") {
				match parse_openings(text) {
					Ok(list) if !list.is_empty() => {
						rep.openings += list.len();
						rep.wall_openings.push((rep.items.len() - 1, list));
					}
					Ok(_) => {}
					Err(_) => bad_openings += 1,
				}
			}
		} else if let Some((base, icon)) = boxk {
			let n = seen.entry(id.to_string()).or_default();
			*n += 1;
			let name = if totals.get(id).copied().unwrap_or(1) > 1 { format!("{base} {n}") } else { base.to_string() };
			// a Unity yaw of θ is -θ here (mirrored Z); the centre of the box stands on its bottom
			let pose = Affine3A::from_rotation_translation(Quat::from_rotation_y(-yaw), Vec3::new(centre.x, bottom, centre.z));
			rep.items.push(RoomItem {
				id: 0,
				name,
				icon: icon.into(),
				kind: RoomKind::Box,
				enabled: true,
				opacity: 0.8,
				distance: 0.6,
				pose,
				size: [sc.x.abs().max(0.01), sc.y.abs().max(0.01), sc.z.abs().max(0.01)],
				source: Some(SOURCE_HF_IMPORT.to_string()),
				anchor: Anchor::Bottom,
				snap_to_floor: true,
				legroom: false,
				style: None,
				folder: None,
				order: 0,
			});
			rep.boxes += 1;
		}
	}

	rep.storeys.sort_unstable();
	if !unknown.is_empty() {
		let list: Vec<String> = unknown.iter().map(|(k, n)| format!("{k} ×{n}")).collect();
		rep.warnings.push(format!("Невідомі блоки пропущено: {}.", list.join(", ")));
	}
	if off_floor > 0 {
		rep.warnings.push(format!("{off_floor} шт.: низ не на підлозі (y ≠ 0) — висоту залишено як у файлі."));
	}
	if tilted > 0 {
		rep.warnings.push(format!("{tilted} шт. нахилені — враховано лише поворот навколо вертикалі."));
	}
	if no_scale > 0 {
		rep.warnings.push(format!("{no_scale} шт. без розміру — взято 1×1×1 м."));
	}
	if bad_openings > 0 {
		rep.warnings.push(format!("{bad_openings} стін із непрочитаними вікнами/дверима."));
	}
	if rep.storeys.len() > 1 {
		let l: Vec<String> = rep.storeys.iter().map(|s| s.to_string()).collect();
		rep.warnings.push(format!("У файлі кілька поверхів ({}); усе покладено на один рівень.", l.join(", ")));
	}
	Ok(rep)
}

#[cfg(test)]
mod tests {
	use super::*;
	use glam::Vec3A;

	// Sample files copied from RUBY's repository (home-fortress-ruby):
	// VRMP/VRMP/Assets/GAME/Tests/Editor/Golden/{room_full_current,room_full_v1,legacy_room_v1_blocks_only}.json
	const FULL_CURRENT: &str = include_str!("../tests/hf_samples/room_full_current.json");
	const FULL_V1: &str = include_str!("../tests/hf_samples/room_full_v1.json");
	const LEGACY: &str = include_str!("../tests/hf_samples/legacy_room_v1_blocks_only.json");

	fn block(id: &str, pos: [f32; 3], yaw_deg: f32, scale: [f32; 3], params: &str) -> String {
		let h = (yaw_deg.to_radians() * 0.5).sin_cos();
		format!(
			r#"{{"blockId":"{id}","position":{{"x":{},"y":{},"z":{}}},"rotation":{{"x":0,"y":{},"z":0,"w":{}}},"scale":{{"x":{},"y":{},"z":{}}},"parameters":[{params}]}}"#,
			pos[0], pos[1], pos[2], h.0, h.1, scale[0], scale[1], scale[2]
		)
	}

	fn room_of(blocks: &[String]) -> String {
		format!(r#"{{"version":1,"floorHeight":0.0,"blocks":[{}]}}"#, blocks.join(","))
	}

	fn near(a: Vec3, b: Vec3) -> bool {
		(a - b).length() < 1e-4
	}

	/// the two end points of an imported wall in play space
	fn ends(w: &RoomItem) -> (Vec3, Vec3) {
		let a = Vec3::from(w.pose.translation);
		let b = Vec3::from(w.pose.transform_point3a(Vec3A::new(w.size[0], 0.0, 0.0)));
		(a, b)
	}

	#[test]
	fn wall_3m_centre_1_1_25_2_yaw_90() {
		// Unity: 3 m long along local Z, centre (1, 1.25, 2), turned 90 degrees about Y -> runs along +X.
		// By hand: ends in Unity (-0.5, 1.25, 2) and (2.5, 1.25, 2); mirror Z -> z = -2;
		// the A end (-Z side) is the start: (-0.5, 0, -2), the end (2.5, 0, -2); height 2.5.
		let json = room_of(&[block("wall", [1.0, 1.25, 2.0], 90.0, [0.1, 2.5, 3.0], "")]);
		let r = import_hf_room(&json).unwrap();
		assert_eq!((r.walls, r.boxes, r.skipped), (1, 0, 0));
		let w = &r.items[0];
		assert_eq!(w.kind, RoomKind::Wall);
		assert!((w.size[0] - 3.0).abs() < 1e-5 && (w.size[1] - 2.5).abs() < 1e-5);
		let (a, b) = ends(w);
		assert!(near(a, Vec3::new(-0.5, 0.0, -2.0)), "start {a}");
		assert!(near(b, Vec3::new(2.5, 0.0, -2.0)), "end {b}");
		assert!(r.warnings.is_empty(), "{:?}", r.warnings);
	}

	#[test]
	fn wall_yaw_0_and_180_and_270() {
		// yaw 0: along +Z in Unity, from z = -2 to z = +2 -> here z = +2 to z = -2
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.25, 0.0], 0.0, [0.1, 2.5, 4.0], "")])).unwrap();
		let (a, b) = ends(&r.items[0]);
		assert!(near(a, Vec3::new(0.0, 0.0, 2.0)) && near(b, Vec3::new(0.0, 0.0, -2.0)), "{a} {b}");
		// yaw 180: the other way round
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.25, 0.0], 180.0, [0.1, 2.5, 4.0], "")])).unwrap();
		let (a, b) = ends(&r.items[0]);
		assert!(near(a, Vec3::new(0.0, 0.0, -2.0)) && near(b, Vec3::new(0.0, 0.0, 2.0)), "{a} {b}");
		// yaw 270: along -X in Unity: from x = +2 to x = -2
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.25, 0.0], 270.0, [0.1, 2.5, 4.0], "")])).unwrap();
		let (a, b) = ends(&r.items[0]);
		assert!(near(a, Vec3::new(2.0, 0.0, 0.0)) && near(b, Vec3::new(-2.0, 0.0, 0.0)), "{a} {b}");
	}

	#[test]
	fn wall_distance_matches_the_import() {
		// the imported wall must really stand where the file says: a point 0.5 m in front of its middle
		let r = import_hf_room(&room_of(&[block("wall", [1.0, 1.25, 2.0], 90.0, [0.1, 2.5, 3.0], "")])).unwrap();
		let w = &r.items[0];
		assert!((w.distance_to(Vec3A::new(1.0, 1.0, -2.0 + 0.5)) - 0.5).abs() < 1e-4);
		assert!((w.distance_to(Vec3A::new(1.0, 1.0, -2.0)) - 0.0).abs() < 1e-4);
		assert!((w.distance_to(Vec3A::new(4.0, 1.0, -2.0)) - 1.5).abs() < 1e-4); // 1.5 m beyond the end
	}

	#[test]
	fn box_pose_size_and_yaw() {
		// a cabinet 0.6 wide (local X) x 1 high x 0.4 deep (local Z), centre (2, 0.5, 1), yaw 90.
		// Unity local X after a 90 degree turn points along -Z, so the width runs along Unity Z;
		// mirrored, it runs along our Z: z in [-1.3, -0.7], x in [1.8, 2.2].
		let json = room_of(&[block("column", [2.0, 0.5, 1.0], 90.0, [0.6, 1.0, 0.4], "")]);
		let r = import_hf_room(&json).unwrap();
		let b = &r.items[0];
		assert_eq!(b.kind, RoomKind::Box);
		assert_eq!(b.name, "Тумба");
		assert_eq!(b.icon, "wardrobe");
		assert_eq!(b.size, [0.6, 1.0, 0.4]);
		assert!(near(Vec3::from(b.pose.translation), Vec3::new(2.0, 0.0, -1.0)));
		assert!((b.distance_to(Vec3A::new(2.0, 0.5, -0.2)) - 0.5).abs() < 1e-4);
		assert!((b.distance_to(Vec3A::new(2.7, 0.5, -1.0)) - 0.5).abs() < 1e-4);
		assert!(b.distance_to(Vec3A::new(2.0, 0.5, -1.0)) < 1e-6);
		assert!(r.warnings.is_empty(), "{:?}", r.warnings);
	}

	#[test]
	fn box_names_are_numbered_only_when_repeated() {
		let json = room_of(&[
			block("column", [0.0, 0.5, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("column", [3.0, 0.5, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("tableFourLeg", [0.0, 0.4, 3.0], 0.0, [1.2, 0.8, 0.6], ""),
		]);
		let names: Vec<String> = import_hf_room(&json).unwrap().items.iter().map(|i| i.name.clone()).collect();
		assert_eq!(names, ["Тумба 1", "Тумба 2", "Стіл на 4 ніжках"]);
	}

	#[test]
	fn game_things_are_skipped_quietly_and_unknown_ones_with_a_warning() {
		let json = room_of(&[
			block("gameNexus", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("gameSpawner", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("gameAirSpawner", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("gameBot", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("baseBlock", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("blockPortal", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("prllppdPortal", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("columnPortal", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
			block("mystery", [0.0, 0.0, 0.0], 0.0, [1.0, 1.0, 1.0], ""),
		]);
		let r = import_hf_room(&json).unwrap();
		assert_eq!((r.walls, r.boxes, r.skipped), (0, 0, 9));
		assert_eq!(r.warnings.len(), 1);
		assert!(r.warnings[0].contains("mystery"));
	}

	#[test]
	fn openings_are_read_and_counted() {
		let p = r#"{"key":"openings","value":"{\"items\":[{\"CenterZ\":0.5,\"CenterY\":0.4,\"WidthM\":0.9,\"HeightM\":2.0,\"Kind\":1,\"DefId\":\"door\",\"Frame\":true,\"Uid\":3},{\"CenterZ\":0.2,\"CenterY\":0.6,\"WidthM\":1.0,\"HeightM\":1.2,\"Kind\":0,\"DefId\":\"win\"}]}"},{"key":"storey","value":"1"},{"key":"groupId","value":"4"}"#;
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.25, 0.0], 0.0, [0.1, 2.5, 4.0], p)])).unwrap();
		assert_eq!(r.openings, 2);
		assert_eq!(r.wall_openings.len(), 1);
		let (idx, list) = &r.wall_openings[0];
		assert_eq!(*idx, 0);
		assert_eq!(list[0].kind, 1);
		assert_eq!(list[0].def_id, "door");
		assert!((list[0].width_m - 0.9).abs() < 1e-6 && (list[0].center_z - 0.5).abs() < 1e-6);
		assert_eq!(list[1].kind, 0);
		assert_eq!(r.storeys, vec![1]);
		// the samples spell the key `wall.openings`; a bare list and an empty one are fine too
		assert_eq!(parse_openings("[]").unwrap().len(), 0);
		assert_eq!(parse_openings(r#"[{"WidthM":1.0}]"#).unwrap()[0].width_m, 1.0);
		assert!(parse_openings("nonsense").is_err());
		// a broken value is a warning, not a failure
		let bad = r#"{"key":"wall.openings","value":"not json"}"#;
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.25, 0.0], 0.0, [0.1, 2.5, 4.0], bad)])).unwrap();
		assert_eq!((r.walls, r.openings, r.warnings.len()), (1, 0, 1));
	}

	#[test]
	fn golden_current_sample() {
		// One wall: scale (5, 2.6, 0.12), centre (2, 0, 3), yaw 90; nexus and spawner are game things.
		// NOTE: her code says wall X = thickness, Z = length (WallTag.EndA/EndB, OpeningRect), so by the real
		// convention this fixture wall is 0.12 m long and 5 m thick; the fixture only tests serialisation.
		let r = import_hf_room(FULL_CURRENT).unwrap();
		assert_eq!((r.walls, r.boxes, r.skipped), (1, 0, 2));
		let w = &r.items[0];
		assert!((w.size[0] - 0.12).abs() < 1e-5 && (w.size[1] - 2.6).abs() < 1e-5);
		let (a, b) = ends(w);
		// along +X in Unity from x = 1.94 to x = 2.06 at z = 3 -> z = -3 here
		assert!((a.x - 1.94).abs() < 1e-4 && (b.x - 2.06).abs() < 1e-4 && (a.z + 3.0).abs() < 1e-4 && (b.z + 3.0).abs() < 1e-4, "{a} {b}");
		// the sample puts the wall CENTRE at y = 0, so its bottom is -1.3: reported, not hidden
		assert!((a.y + 1.3).abs() < 1e-4);
		assert!(r.warnings.iter().any(|m| m.contains("не на підлозі")), "{:?}", r.warnings);
		assert!(r.items.iter().all(|i| i.source.as_deref() == Some(SOURCE_HF_IMPORT)));
		assert_eq!(r.openings, 0); // the key there is `wall.openings` with `[]`
	}

	#[test]
	fn golden_v1_sample_matches_current() {
		let (a, b) = (import_hf_room(FULL_CURRENT).unwrap(), import_hf_room(FULL_V1).unwrap());
		assert_eq!((a.walls, a.boxes, a.skipped), (b.walls, b.boxes, b.skipped));
		assert_eq!(a.items[0].pose, b.items[0].pose);
	}

	#[test]
	fn legacy_sample_without_scale() {
		// a wall with no scale (unit cube) and a baseBlock; the wall is 1 m long along Z, its bottom -0.5
		let r = import_hf_room(LEGACY).unwrap();
		assert_eq!((r.walls, r.boxes, r.skipped), (1, 0, 1));
		assert_eq!(r.items[0].size, [1.0, 1.0, 0.0]);
		let (a, b) = ends(&r.items[0]);
		assert!(near(a, Vec3::new(0.0, -0.5, -0.5)) && near(b, Vec3::new(0.0, -0.5, -1.5)), "{a} {b}");
	}

	#[test]
	fn rejects_garbage_and_newer_versions() {
		assert!(import_hf_room("not json").is_err());
		let e = import_hf_room(r#"{"version":2,"blocks":[]}"#).unwrap_err();
		assert!(e.contains("новішої"));
		// an empty room is fine
		let r = import_hf_room(r#"{"blocks":[]}"#).unwrap();
		assert!(r.items.is_empty());
		assert!(r.summary().starts_with("Стін: 0"));
	}

	#[test]
	fn tilted_block_and_floor_snap() {
		// a wall whose bottom is 3 cm off the floor snaps to it; a table turned upside down is reported
		let r = import_hf_room(&room_of(&[block("wall", [0.0, 1.28, 0.0], 0.0, [0.1, 2.5, 2.0], "")])).unwrap();
		assert_eq!(r.items[0].pose.translation.y, 0.0);
		assert!(r.warnings.is_empty());
		let upside_down = format!(
			r#"{{"blockId":"tablePedestal","position":{{"x":0,"y":0.4,"z":0}},"rotation":{{"x":0,"y":0,"z":1,"w":0}},"scale":{{"x":1,"y":0.8,"z":1}}}}"#
		);
		let r = import_hf_room(&room_of(&[upside_down])).unwrap();
		assert_eq!(r.boxes, 1);
		assert!(r.warnings.iter().any(|m| m.contains("нахилені")));
	}
}
