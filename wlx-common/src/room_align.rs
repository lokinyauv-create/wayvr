//! «Кімната»: put the whole room back when it has drifted, and notice that it has.
//!
//! - [`find`]: the user touches any two real corners; the program works out which corners of the drawn
//!   room they are and how the room has to move.
//! - [`stations_moved`]: the lighthouse driver writes down where the base stations are, counted from ONE of
//!   them. When that one is bumped, the whole tracking space (and the room) goes with it, and all the others
//!   seem to move together.
//!
//! Pure maths. Created with Claude (AI).

use std::collections::BTreeMap;

use glam::{Affine3A, Quat, Vec3};

use crate::room::{RoomData, RoomKind};
use crate::room_chain::P;

/// the two touches must be at least this far apart: the turn is worked out from them
pub const MIN_APART: f32 = 1.0;
/// how much the distance between the touches may differ from the drawn one
const LEN_TOL: f32 = 0.12;
/// another answer that is nearly as good: better to ask than to guess
const CLEARLY_BETTER: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlignErr {
	/// fewer than two corners are drawn
	NoCorners,
	TooClose,
	/// no two drawn corners are that far apart
	NoMatch,
	/// two different answers fit
	Unclear,
}

fn dist(a: P, b: P) -> f32 {
	(a[0] - b[0]).hypot(a[1] - b[1])
}

fn wrap(a: f32) -> f32 {
	a.sin().atan2(a.cos())
}

/// All corners of the walls (floor plane, room frame), each one once
pub fn wall_corners(d: &RoomData) -> Vec<P> {
	let mut out: Vec<P> = Vec::new();
	for i in d.items.iter().filter(|i| i.kind == RoomKind::Wall && !crate::room_things::is_opening(i)) {
		for x in [0.0, i.size[0]] {
			let p = i.pose.transform_point3(Vec3::new(x, 0.0, 0.0));
			if out.iter().all(|o| dist(*o, [p.x, p.z]) > 0.05) {
				out.push([p.x, p.z]);
			}
		}
	}
	out
}

/// `touches` as they are now (room frame) -> the move that brings them onto the drawn corners.
/// The drift is small against the room, so among the pairs that fit the smallest move wins.
pub fn find(corners: &[P], touches: [P; 2]) -> Result<Affine3A, AlignErr> {
	if corners.len() < 2 {
		return Err(AlignErr::NoCorners);
	}
	let len = dist(touches[0], touches[1]);
	if len < MIN_APART {
		return Err(AlignErr::TooClose);
	}
	let ang = |a: P, b: P| (-(b[1] - a[1])).atan2(b[0] - a[0]);
	let mid = |a: P, b: P| Vec3::new((a[0] + b[0]) * 0.5, 0.0, (a[1] + b[1]) * 0.5);
	let from = mid(touches[0], touches[1]);
	let mut found: Vec<(f32, Affine3A)> = Vec::new();
	for (i, a) in corners.iter().enumerate() {
		for (j, b) in corners.iter().enumerate() {
			if i == j || (dist(*a, *b) - len).abs() > LEN_TOL {
				continue;
			}
			let yaw = wrap(ang(*a, *b) - ang(touches[0], touches[1]));
			let to = mid(*a, *b);
			let m = Affine3A::from_translation(to) * Affine3A::from_quat(Quat::from_rotation_y(yaw)) * Affine3A::from_translation(-from);
			// how far the two touched points themselves travel
			let cost = touches.iter().map(|t| {
				let p = Vec3::new(t[0], 0.0, t[1]);
				m.transform_point3(p).distance(p)
			});
			found.push((cost.fold(0.0, f32::max), m));
		}
	}
	found.sort_by(|a, b| a.0.total_cmp(&b.0));
	let Some(best) = found.first() else { return Err(AlignErr::NoMatch) };
	if found.get(1).is_some_and(|s| s.0 - best.0 < CLEARLY_BETTER) {
		return Err(AlignErr::Unclear);
	}
	Ok(best.1)
}

/// serial number of a base station -> its place
pub type Stations = BTreeMap<String, [f32; 3]>;

/// The places of the stations from `lighthousedb.json` of the lighthouse driver
pub fn parse_stations(json: &str) -> Option<Stations> {
	let v: serde_json::Value = serde_json::from_str(json).ok()?;
	// several universes: the one used last
	let u = v.get("known_universes")?.as_array()?.iter().max_by_key(|u| {
		u.get("lastChaperoneCommit").and_then(|c| c.as_str()).and_then(|c| c.parse::<u64>().ok()).unwrap_or(0)
	})?;
	let mut out = Stations::new();
	for b in u.get("base_stations")?.as_array()? {
		let serial = b.get("base_serial_number")?.as_u64()?;
		let pose = b.get("target_pose")?.get("pose")?.as_array()?;
		if pose.len() != 7 {
			return None;
		}
		let f = |i: usize| pose[i].as_f64().map(|x| x as f32);
		out.insert(format!("{serial:08X}"), [f(4)?, f(5)?, f(6)?]);
	}
	(out.len() >= 2).then_some(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Drift {
	/// too few stations are known to tell
	Unknown,
	Still,
	/// one station was moved, the room stays where it is
	OneStation(String, f32),
	/// the whole tracking space has moved by about this many metres
	Room(f32),
}

/// the stations are measured again and again; smaller changes than this mean nothing (seen live: 3-6 cm)
pub const STATION_NOISE: f32 = 0.08;

/// Best level move (turn + shift) of `a` onto `b`, and the largest error that is left
fn fit(pairs: &[([f32; 3], [f32; 3])]) -> (Affine3A, f32) {
	let n = pairs.len() as f32;
	let (mut ca, mut cb) = (Vec3::ZERO, Vec3::ZERO);
	for (a, b) in pairs {
		ca += Vec3::from(*a) / n;
		cb += Vec3::from(*b) / n;
	}
	let (mut s, mut c) = (0.0f32, 0.0f32);
	for (a, b) in pairs {
		let (p, q) = (Vec3::from(*a) - ca, Vec3::from(*b) - cb);
		c += p.x * q.x + p.z * q.z;
		s += p.z * q.x - p.x * q.z;
	}
	let m = Affine3A::from_translation(cb) * Affine3A::from_quat(Quat::from_rotation_y(s.atan2(c))) * Affine3A::from_translation(-ca);
	let err = pairs.iter().map(|(a, b)| m.transform_point3((*a).into()).distance((*b).into())).fold(0.0, f32::max);
	(m, err)
}

/// Compare the stations of the moment the room was drawn with those of now
pub fn stations_moved(then: &Stations, now: &Stations) -> Drift {
	stations_move(then, now).0
}

/// How Monado turns the space of the lighthouse driver into its own: the standing pose of SteamVR's room setup
/// (`load_chaperone` in its `steamvr_lh` driver: turn(-yaw) * (p + translation))
pub fn parse_setup(db: &str, chaperone: &str) -> Option<Affine3A> {
	let text = |v: &serde_json::Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
	let db: serde_json::Value = serde_json::from_str(db).ok()?;
	let ch: serde_json::Value = serde_json::from_str(chaperone).ok()?;
	let list = ch.get("universes")?.as_array()?;
	let u = db.get("known_universes")?.as_array()?.iter().find_map(|k| list.iter().find(|u| text(&u["universeID"]) == text(&k["id"])))?;
	let s = u.get("standing")?;
	let t = s.get("translation")?.as_array().filter(|t| t.len() == 3)?;
	let f = |i: usize| t[i].as_f64().map(|x| x as f32).filter(|x| x.is_finite());
	let yaw = s.get("yaw")?.as_f64().filter(|y| y.is_finite())? as f32;
	Some(Affine3A::from_quat(Quat::from_rotation_y(-yaw)) * Affine3A::from_translation(Vec3::new(f(0)?, f(1)?, f(2)?)))
}

/// The same, and the move itself (in the space of the driver) when the whole space has moved
pub fn stations_move(then: &Stations, now: &Stations) -> (Drift, Option<Affine3A>) {
	let common: Vec<(&String, [f32; 3], [f32; 3])> = then.iter().filter_map(|(k, a)| now.get(k).map(|b| (k, *a, *b))).collect();
	let largest = |skip: Option<usize>, m: &Affine3A| {
		common.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, (_, a, _))| m.transform_point3((*a).into()).distance((*a).into())).fold(0.0, f32::max)
	};
	if common.len() < 3 {
		return (Drift::Unknown, None);
	}
	if common.iter().all(|(_, a, b)| Vec3::from(*a).distance((*b).into()) < STATION_NOISE) {
		return (Drift::Still, None);
	}
	let all: Vec<_> = common.iter().map(|(_, a, b)| (*a, *b)).collect();
	let (m, err) = fit(&all);
	if err < STATION_NOISE {
		return (Drift::Room(largest(None, &m)), Some(m));
	}
	// With three stations left the rest can still vouch for each other; with two it would be a guess
	if common.len() < 4 {
		return (Drift::Unknown, None);
	}
	let best = (0..common.len())
		.map(|skip| {
			let rest: Vec<_> = all.iter().enumerate().filter(|(i, _)| *i != skip).map(|(_, p)| *p).collect();
			let (m, err) = fit(&rest);
			(skip, m, err)
		})
		.min_by(|a, b| a.2.total_cmp(&b.2));
	match best {
		Some((skip, m, err)) if err < STATION_NOISE => {
			let moved = largest(Some(skip), &m);
			if moved < STATION_NOISE {
				let (k, a, b) = &common[skip];
				(Drift::OneStation((*k).clone(), Vec3::from(*a).distance((*b).into())), None)
			} else {
				(Drift::Room(moved), Some(m))
			}
		}
		_ => (Drift::Unknown, None),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const ROOM: [P; 6] = [[0.0, 0.0], [5.2, 0.0], [5.2, 3.1], [3.4, 3.1], [3.4, 2.2], [0.0, 2.2]];

	fn moved(p: P, m: &Affine3A) -> P {
		let q = m.transform_point3(Vec3::new(p[0], 0.0, p[1]));
		[q.x, q.z]
	}

	#[test]
	fn two_corners_bring_the_room_back() {
		let drift = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.12), Vec3::new(0.35, 0.0, -0.2));
		for (i, j) in [(0, 1), (1, 2), (0, 2), (5, 1), (3, 0)] {
			let m = find(&ROOM, [moved(ROOM[i], &drift), moved(ROOM[j], &drift)]).unwrap();
			for c in ROOM {
				let back = moved(moved(c, &drift), &m);
				assert!(dist(back, c) < 1e-3, "{i}-{j}: {back:?} {c:?}");
			}
		}
	}

	#[test]
	fn no_guessing() {
		assert_eq!(find(&ROOM, [[0.0, 0.0], [0.4, 0.0]]), Err(AlignErr::TooClose));
		assert_eq!(find(&ROOM, [[0.0, 0.0], [9.0, 0.0]]), Err(AlignErr::NoMatch));
		assert_eq!(find(&ROOM[..1], [[0.0, 0.0], [2.0, 0.0]]), Err(AlignErr::NoCorners));
		// a square turned by 45 degrees fits two ways
		let sq = [[1.0, 1.0], [-1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]];
		let r = 2f32.sqrt();
		assert_eq!(find(&sq, [[r, 0.0], [0.0, r]]), Err(AlignErr::Unclear));
	}

	fn stations() -> Stations {
		[("A", [0.0, 0.0, 0.0]), ("B", [3.5, 0.3, 1.0]), ("C", [-1.5, -0.6, 3.0]), ("D", [2.0, 0.2, 4.5])]
			.into_iter()
			.map(|(k, v)| (k.to_string(), v))
			.collect()
	}

	#[test]
	fn drift_from_stations() {
		let then = stations();
		assert_eq!(stations_moved(&then, &then), Drift::Still);
		// one ordinary station is bumped
		let mut now = then.clone();
		now.insert("C".into(), [-1.2, -0.6, 3.0]);
		assert!(matches!(stations_moved(&then, &now), Drift::OneStation(k, d) if k == "C" && (d - 0.3).abs() < 1e-3));
		// the main station (always at zero) is bumped: all the others move together
		let m = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.05), Vec3::new(0.2, 0.0, 0.1));
		let now: Stations = then.iter().map(|(k, p)| (k.clone(), if k == "A" { *p } else { m.transform_point3((*p).into()).into() })).collect();
		assert!(matches!(stations_moved(&then, &now), Drift::Room(d) if d > 0.1));
		// too few stations
		let two: Stations = then.iter().take(2).map(|(k, v)| (k.clone(), *v)).collect();
		assert_eq!(stations_moved(&then, &two), Drift::Unknown);
	}

	#[test]
	fn reads_the_file_of_the_driver() {
		let t = r#"{"known_universes":[{"base_stations":[
			{"base_serial_number":2712847316,"target_pose":{"pose":[1,0,0,0,0,0,0],"variance":0}},
			{"base_serial_number":439041101,"target_pose":{"pose":[1,0,0,0,3.5,0.3,1.0],"variance":0}}],"id":"1","lastChaperoneCommit":"5"}]}"#;
		let s = parse_stations(t).unwrap();
		assert_eq!(s["A1B2C3D4"], [0.0; 3]);
		assert_eq!(s["1A2B3C4D"], [3.5, 0.3, 1.0]);
		assert!(parse_stations("{}").is_none() && parse_stations("x").is_none());
	}

	#[test]
	fn the_room_setup_is_read_like_monado_does() {
		let k = parse_setup(r#"{"known_universes":[{"id":"5"}]}"#, r#"{"universes":[{"universeID":"5","standing":{"translation":[1,2,3],"yaw":1.5707964}}]}"#).unwrap();
		// p = 0: the translation turned by -90 degrees around y
		assert!(k.transform_point3(Vec3::ZERO).distance(Vec3::new(-3.0, 2.0, 1.0)) < 1e-4, "{k:?}");
		assert!(parse_setup("{}", "{}").is_none());
	}

	#[test]
	fn the_move_of_the_stations_is_found() {
		let then: Stations = [("A", [0.0, 0.0, 0.0]), ("B", [4.0, 0.2, 0.5]), ("C", [3.0, 0.0, -4.0]), ("D", [0.2, 0.4, -3.8])].into_iter().map(|(k, p)| (k.to_string(), p)).collect();
		let m = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.1), Vec3::new(0.3, 0.0, -0.1));
		let now = then.iter().map(|(k, p)| (k.clone(), m.transform_point3((*p).into()).into())).collect();
		assert!(stations_move(&then, &now).1.unwrap().abs_diff_eq(m, 1e-3));
		assert!(stations_move(&then, &then).1.is_none());
	}
}
