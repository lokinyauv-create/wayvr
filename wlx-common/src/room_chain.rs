//! «Стіни по кутах»: a closed (or open) chain of floor corners touched by the user with a controller.
//! The chain keeps the VERTICES; the walls are derived from it, so every corner is shared by exactly two
//! neighbouring walls (no gaps, no overlaps) and moving a vertex moves both walls.
//! Pure logic only (no input, no files), so it is unit-tested here.
//!
//! The idea (a polyline of shared corners, right-angle snapping to the previous wall, snapshot undo)
//! comes from RUBY's «Home Fortress Redactor» (GPL-3.0): `Build/Parallelepiped/WallBuilder.cs`,
//! `WallJointSolver.cs`, `BoxBuildState.cs` and `Build/Ortho`. The code here is written from scratch.
//! Coordinates are the floor plane (x, z) in play-space metres; the wall bottom is always y = 0
//! (the Y of a touch is ignored, except for the ceiling-height action).

use glam::{Affine3A, Quat, Vec3};
use serde::{Deserialize, Serialize};

/// walls shorter than this are thrown away (metres). A real room has small ledges, so this is only as long as
/// a double touch of the same corner needs
pub const MIN_WALL: f32 = 0.15;
/// a touch closer than this to the first corner closes the room (metres)
pub const CLOSE_DIST: f32 = 0.20;
/// right-angle snapping works when the angle is off by less than this (degrees)
pub const SNAP_DEG: f32 = 10.0;
/// a corner can be picked up when the hand is closer than this (metres)
pub const PICK_DIST: f32 = 0.25;
pub const MIN_HEIGHT: f32 = 1.0;
pub const MAX_HEIGHT: f32 = 6.0;
const HISTORY_MAX: usize = 100;

pub type P = [f32; 2];

fn dist(a: P, b: P) -> f32 {
	(a[0] - b[0]).hypot(a[1] - b[1])
}

/// What is saved and what undo restores
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ChainState {
	pub verts: Vec<P>,
	pub closed: bool,
	pub height: Option<f32>,
	#[serde(default)]
	pub raw: Vec<P>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Chain {
	/// corners in the order they were touched
	#[serde(default)]
	pub verts: Vec<P>,
	/// the last corner is joined to the first one by one more wall
	#[serde(default)]
	pub closed: bool,
	/// height of all walls of the chain; None = the global `wall_height`
	#[serde(default)]
	pub height: Option<f32>,
	/// the corners exactly as they were touched; `verts` are worked out from ALL of them (see `straighten`)
	#[serde(default)]
	pub raw: Vec<P>,
	/// the last corner is only where a line drawn along the wall has stopped («Обвести»)
	#[serde(default)]
	pub loose_end: bool,
	/// ids of the derived `RoomItem` walls, wall i = verts[i] -> verts[i + 1] (the closing wall is last)
	#[serde(default)]
	pub wall_ids: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
	/// the new wall would be shorter than `MIN_WALL` (also: the same point twice)
	TooClose,
	/// the closing wall would be shorter than `MIN_WALL`, or fewer than 3 corners
	CannotClose,
	AlreadyClosed,
	/// the new wall would run through another one: a wrong point
	Crosses,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AddResult {
	Added,
	Closed,
	Rejected(Reject),
}

/// What the next touch would do (for the live preview)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
	Point(P),
	Close,
	None,
}

fn wrap_angle(mut a: f32) -> f32 {
	use std::f32::consts::{PI, TAU};
	while a > PI {
		a -= TAU;
	}
	while a <= -PI {
		a += TAU;
	}
	a
}

/// Right-angle snapping of the wall `from` -> `to`: its angle goes to 0 / 90 / 180 / 270 degrees relative to
/// the previous wall (direction `prev_dir`) when it is less than `SNAP_DEG` off; the length is rounded to 1 cm.
/// Without a previous wall only the length is rounded.
pub fn snap_ortho(prev_dir: Option<P>, from: P, to: P) -> P {
	let (dx, dz) = (to[0] - from[0], to[1] - from[1]);
	let len = dx.hypot(dz);
	if len < 1e-6 {
		return to;
	}
	let mut ang = dz.atan2(dx);
	if let Some(pd) = prev_dir
		&& pd[0].hypot(pd[1]) > 1e-6
	{
		let r = pd[1].atan2(pd[0]);
		let rel = wrap_angle(ang - r);
		let snapped = (rel / std::f32::consts::FRAC_PI_2).round() * std::f32::consts::FRAC_PI_2;
		if (rel - snapped).abs() < SNAP_DEG.to_radians() {
			ang = r + snapped;
		}
	}
	let len = (len * 100.0).round() / 100.0;
	[from[0] + len * ang.cos(), from[1] + len * ang.sin()]
}

/// Do the walls a-b and c-d run through each other? (a common end is not a crossing)
fn cross(a: P, b: P, c: P, d: P) -> bool {
	let side = |p: P, q: P, r: P| (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
	let (s1, s2, s3, s4) = (side(a, b, c), side(a, b, d), side(c, d, a), side(c, d, b));
	s1 * s2 < 0.0 && s3 * s4 < 0.0
}

/// a corner may be moved this far (metres) by the straightening; more means the room is not like that
const MAX_STRAIGHTEN: f32 = 0.20;

/// The corners of a room with right angles, from all touches together. Snapping every new wall to the one
/// before it lets a small error of a short first wall grow over the whole room; here the direction comes
/// from all the walls (long ones count more), every wall lies in the middle of its touches, and the corners
/// are where the walls meet. Walls that are clearly at another angle (`SNAP_DEG`) keep their ends.
pub fn straighten(raw: &[P], closed: bool) -> Vec<P> {
	let n = raw.len();
	if n < 3 {
		return raw.to_vec();
	}
	let edges = if closed { n } else { n - 1 };
	let edge = |i: usize| {
		let (a, b) = (raw[i], raw[(i + 1) % n]);
		(dist(a, b), (b[1] - a[1]).atan2(b[0] - a[0]))
	};
	// how far an angle is from the grid turned by `dir`: -45..45 degrees
	let quarter = std::f32::consts::FRAC_PI_2;
	let off = |ang: f32, dir: f32| {
		let r = (ang - dir) / quarter;
		(r - r.round()) * quarter
	};
	let limit = SNAP_DEG.to_radians();
	let Some(longest) = (0..edges).max_by(|a, b| edge(*a).0.total_cmp(&edge(*b).0)) else { return raw.to_vec() };
	let mut dir = edge(longest).1;
	for _ in 0..3 {
		let (mut sum, mut w) = (0.0, 0.0);
		for (len, ang) in (0..edges).map(edge) {
			let o = off(ang, dir);
			if o.abs() < limit {
				// the error of the angle of a wall falls with its length: weight = length squared
				sum += o * len * len;
				w += len * len;
			}
		}
		if w > 0.0 {
			dir += sum / w;
		}
	}
	let (s, c) = dir.sin_cos();
	let to = |p: P| [p[0] * c + p[1] * s, -p[0] * s + p[1] * c];
	let from = |p: P| [p[0] * c - p[1] * s, p[0] * s + p[1] * c];
	let pts: Vec<P> = raw.iter().map(|p| to(*p)).collect();
	// 0: along the first axis (its second coordinate is one number), 1: along the second axis, None: free
	let kind: Vec<Option<usize>> = (0..edges)
		.map(|i| {
			let (_, ang) = edge(i);
			(off(ang, dir).abs() < limit).then(|| if ((ang - dir) / quarter).round() as i64 % 2 == 0 { 0 } else { 1 })
		})
		.collect();
	let mut out = pts.clone();
	for axis in 0..2 {
		// walls of the same direction in a row are one straight line
		let fixed = 1 - axis;
		let on = |i: usize| kind[i] == Some(axis);
		if closed && (0..edges).all(on) {
			return raw.to_vec();
		}
		let start = if closed { (0..edges).find(|i| !on(*i)).unwrap_or(0) } else { 0 };
		let mut k = 0;
		while k < edges {
			let i = (start + k) % edges;
			if !on(i) {
				k += 1;
				continue;
			}
			let mut members = vec![i];
			while k < edges && on((start + k) % edges) {
				members.push(((start + k) % edges + 1) % n);
				k += 1;
			}
			let mean = members.iter().map(|m| pts[*m][fixed]).sum::<f32>() / members.len() as f32;
			for m in members {
				out[m][fixed] = mean;
			}
		}
	}
	let out: Vec<P> = out.into_iter().map(from).collect();
	if out.iter().zip(raw).any(|(a, b)| dist(*a, *b) > MAX_STRAIGHTEN) { raw.to_vec() } else { out }
}

/// Pose and size of the wall a -> b in the `RoomItem` convention (x axis along the wall, origin at `a`,
/// size = (length, height, 0)). None when the wall has no length.
pub fn wall_pose(a: P, b: P, height: f32) -> Option<(Affine3A, [f32; 3])> {
	let (dx, dz) = (b[0] - a[0], b[1] - a[1]);
	let len = dx.hypot(dz);
	if len < 0.02 {
		return None;
	}
	let yaw = (-dz).atan2(dx);
	Some((Affine3A::from_rotation_translation(Quat::from_rotation_y(yaw), Vec3::new(a[0], 0.0, a[1])), [len, height, 0.0]))
}

impl Chain {
	pub fn state(&self) -> ChainState {
		ChainState { verts: self.verts.clone(), closed: self.closed, height: self.height, raw: self.raw.clone() }
	}

	pub fn restore(&mut self, s: ChainState) {
		self.verts = s.verts;
		self.closed = s.closed;
		self.height = s.height;
		self.raw = s.raw;
	}

	pub fn is_empty(&self) -> bool {
		self.verts.is_empty()
	}

	/// number of walls (the closing one included)
	pub fn wall_count(&self) -> usize {
		match self.verts.len() {
			0 | 1 => 0,
			n if self.closed => n,
			n => n - 1,
		}
	}

	/// ends of wall i: the end of wall i is the start of wall i + 1 (the same vertex)
	pub fn wall_ends(&self, i: usize) -> Option<(P, P)> {
		if i >= self.wall_count() {
			return None;
		}
		Some((self.verts[i], self.verts[(i + 1) % self.verts.len()]))
	}

	pub fn walls(&self, height: f32) -> Vec<(Affine3A, [f32; 3])> {
		(0..self.wall_count())
			.filter_map(|i| self.wall_ends(i))
			.filter_map(|(a, b)| wall_pose(a, b, height))
			.collect()
	}

	pub fn total_length(&self) -> f32 {
		(0..self.wall_count()).filter_map(|i| self.wall_ends(i)).map(|(a, b)| dist(a, b)).sum()
	}

	/// the touched corners; a room saved by an older version has only the straightened ones
	fn touched(&self) -> Vec<P> {
		if self.raw.len() == self.verts.len() { self.raw.clone() } else { self.verts.clone() }
	}

	/// all corners after one more touch at `p`
	fn with_point(&self, p: P, ortho: bool) -> Vec<P> {
		let mut raw = self.touched();
		raw.push(p);
		if ortho { straighten(&raw, false) } else { raw }
	}

	/// would the wall `a` -> `b` run through one of the walls that are there?
	fn crosses(&self, a: P, b: P) -> bool {
		(0..self.wall_count()).filter_map(|i| self.wall_ends(i)).any(|(c, d)| {
			let shared = [a, b].iter().any(|p| dist(*p, c) < 1e-4 || dist(*p, d) < 1e-4);
			!shared && cross(a, b, c, d)
		})
	}

	/// What a touch at `raw` would do
	pub fn next(&self, raw: P, ortho: bool) -> Next {
		if self.closed {
			return Next::None;
		}
		if self.verts.is_empty() {
			return Next::Point(raw);
		}
		if self.verts.len() >= 3 && dist(raw, self.verts[0]) < CLOSE_DIST {
			return Next::Close;
		}
		Next::Point(self.with_point(raw, ortho).last().copied().unwrap_or(raw))
	}

	/// A touch at `raw`: a new corner, or (near the first corner of 3+) closing the room
	pub fn add_point(&mut self, raw: P, ortho: bool) -> AddResult {
		if self.closed {
			return AddResult::Rejected(Reject::AlreadyClosed);
		}
		match self.next(raw, ortho) {
			Next::None => AddResult::Rejected(Reject::AlreadyClosed),
			Next::Close => match self.close(ortho) {
				Ok(()) => AddResult::Closed,
				Err(r) => AddResult::Rejected(r),
			},
			Next::Point(p) => {
				if let Some(&last) = self.verts.last() {
					// the same point twice, or a wall that is too short
					if dist(last, p) < MIN_WALL || self.touched().last().is_some_and(|l| dist(*l, raw) < MIN_WALL) {
						return AddResult::Rejected(Reject::TooClose);
					}
					// a point back on the first corner (before 3 corners exist) would make a zero-area room
					if dist(p, self.verts[0]) < CLOSE_DIST {
						return AddResult::Rejected(Reject::TooClose);
					}
					if self.crosses(last, p) {
						return AddResult::Rejected(Reject::Crosses);
					}
				}
				let verts = self.with_point(raw, ortho);
				self.raw = self.touched();
				self.raw.push(raw);
				self.verts = verts;
				self.loose_end = false;
				AddResult::Added
			}
		}
	}

	/// A line was drawn along the walls («Обвести»): `corners` are the old corners and the new ones. True if
	/// the room is closed now
	pub fn traced(&mut self, corners: Vec<P>, ortho: bool) -> bool {
		let round = crate::room_trace::closed(&corners, false);
		self.closed = round.is_some();
		self.raw = round.unwrap_or(corners);
		self.verts = if ortho { straighten(&self.raw, self.closed) } else { self.raw.clone() };
		self.loose_end = !self.closed;
		self.closed
	}

	/// Join the last corner to the first one (needs 3 corners and a closing wall of at least `MIN_WALL`)
	pub fn close(&mut self, ortho: bool) -> Result<(), Reject> {
		if self.closed {
			return Err(Reject::AlreadyClosed);
		}
		// a drawn line stops somewhere on a wall: the wall goes on to the corner
		if self.loose_end
			&& let Some(c) = crate::room_trace::closed(&self.touched(), true)
		{
			self.raw = c;
			self.verts = if ortho { straighten(&self.raw, true) } else { self.raw.clone() };
			self.closed = true;
			self.loose_end = false;
			return Ok(());
		}
		let n = self.verts.len();
		if n < 3 || dist(self.verts[n - 1], self.verts[0]) < MIN_WALL {
			return Err(Reject::CannotClose);
		}
		if self.crosses(self.verts[n - 1], self.verts[0]) {
			return Err(Reject::Crosses);
		}
		self.raw = self.touched();
		if ortho {
			self.verts = straighten(&self.raw, true);
		}
		self.closed = true;
		Ok(())
	}

	pub fn set_height(&mut self, h: f32) {
		self.height = Some(h.clamp(MIN_HEIGHT, MAX_HEIGHT));
	}

	/// The corner closest to `p` within `max` metres
	pub fn nearest_vertex(&self, p: P, max: f32) -> Option<usize> {
		self.verts
			.iter()
			.enumerate()
			.map(|(i, v)| (i, dist(*v, p)))
			.filter(|(_, d)| *d <= max)
			.min_by(|a, b| a.1.total_cmp(&b.1))
			.map(|(i, _)| i)
	}

	/// Would moving corner `i` to `to` keep both its walls at least `MIN_WALL` long?
	pub fn can_move(&self, i: usize, to: P) -> bool {
		let n = self.verts.len();
		if i >= n {
			return false;
		}
		let prev = if i > 0 { Some(self.verts[i - 1]) } else if self.closed && n > 1 { Some(self.verts[n - 1]) } else { None };
		let next = if i + 1 < n { Some(self.verts[i + 1]) } else if self.closed && n > 1 { Some(self.verts[0]) } else { None };
		prev.is_none_or(|p| dist(p, to) >= MIN_WALL) && next.is_none_or(|p| dist(p, to) >= MIN_WALL)
	}

	/// Move corner `i`: both walls that share it follow (they are derived from the corner)
	pub fn move_vertex(&mut self, i: usize, to: P) -> bool {
		if !self.can_move(i, to) {
			return false;
		}
		self.raw = self.touched();
		self.verts[i] = to;
		self.raw[i] = to;
		true
	}
}

/// Snapshot undo / redo of a chain
#[derive(Clone, Debug, Default)]
pub struct History {
	undo: Vec<ChainState>,
	redo: Vec<ChainState>,
}

impl History {
	pub const fn new() -> Self {
		Self { undo: Vec::new(), redo: Vec::new() }
	}

	/// Remember the state from BEFORE a change that really happened
	pub fn commit(&mut self, before: ChainState) {
		self.undo.push(before);
		if self.undo.len() > HISTORY_MAX {
			self.undo.remove(0);
		}
		self.redo.clear();
	}

	pub fn undo(&mut self, chain: &mut Chain) -> bool {
		let Some(prev) = self.undo.pop() else { return false };
		self.redo.push(chain.state());
		chain.restore(prev);
		true
	}

	pub fn redo(&mut self, chain: &mut Chain) -> bool {
		let Some(next) = self.redo.pop() else { return false };
		self.undo.push(chain.state());
		chain.restore(next);
		true
	}

	pub fn clear(&mut self) {
		self.undo.clear();
		self.redo.clear();
	}

	pub fn can_undo(&self) -> bool {
		!self.undo.is_empty()
	}

	pub fn can_redo(&self) -> bool {
		!self.redo.is_empty()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn square(ortho: bool) -> Chain {
		let mut c = Chain::default();
		for p in [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [0.0, 2.0]] {
			assert_eq!(c.add_point(p, ortho), AddResult::Added);
		}
		c
	}

	#[test]
	fn square_closes_with_four_shared_walls() {
		let mut c = square(true);
		assert_eq!(c.wall_count(), 3);
		// touching near the first corner closes the room
		assert_eq!(c.add_point([0.1, 0.05], true), AddResult::Closed);
		assert!(c.closed);
		assert_eq!(c.wall_count(), 4);
		assert!((c.total_length() - 10.0).abs() < 1e-4);
		assert_eq!(c.add_point([5.0, 5.0], true), AddResult::Rejected(Reject::AlreadyClosed));
	}

	#[test]
	fn walls_meet_end_to_start() {
		let mut c = square(true);
		c.close(true).unwrap();
		let walls = c.walls(2.5);
		assert_eq!(walls.len(), 4);
		for i in 0..4 {
			let (pose, size) = &walls[i];
			let end = pose.transform_point3(Vec3::new(size[0], 0.0, 0.0));
			let next_start = walls[(i + 1) % 4].0.translation;
			assert!((end.x - next_start.x).abs() < 1e-4 && (end.z - next_start.z).abs() < 1e-4, "wall {i}: {end:?} vs {next_start:?}");
			assert!(end.y.abs() < 1e-6);
		}
	}

	#[test]
	fn ortho_snaps_to_right_angles_and_rounds() {
		// previous wall runs along +x; a wall 5 degrees off a left/right turn snaps to exactly 90
		let a = snap_ortho(Some([1.0, 0.0]), [3.0, 0.0], [3.0 + 2.0 * 5f32.to_radians().sin(), 2.0 * 5f32.to_radians().cos()]);
		assert!((a[0] - 3.0).abs() < 1e-3 && (a[1] - 2.0).abs() < 1e-3, "{a:?}");
		// straight on (0 degrees) and back (180)
		let b = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [2.004, 0.1]);
		assert!((b[1]).abs() < 1e-4 && (b[0] - 2.0).abs() < 0.011);
		let c = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [-1.5, 0.05]);
		assert!(c[1].abs() < 1e-4 && (c[0] + 1.5).abs() < 0.011);
		// 20 degrees off is not snapped
		let d = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [2.0 * 20f32.to_radians().cos(), 2.0 * 20f32.to_radians().sin()]);
		assert!((d[1] - 2.0 * 20f32.to_radians().sin()).abs() < 0.011);
		// the length is rounded to 1 cm
		let e = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [0.0, 1.2349]);
		assert!((e[1] - 1.23).abs() < 1e-4);
		// no previous wall: any angle stays, the length is rounded
		let f = snap_ortho(None, [0.0, 0.0], [1.0, 1.0]);
		assert!((f[0] - f[1]).abs() < 1e-3 && (f[0].hypot(f[1]) - 1.41).abs() < 1e-3);
	}

	#[test]
	fn ortho_off_keeps_raw_point() {
		let mut c = Chain::default();
		c.add_point([0.0, 0.0], false);
		c.add_point([2.0, 0.3], false);
		c.add_point([2.4, 2.0], false);
		assert_eq!(c.verts[2], [2.4, 2.0]);
	}

	#[test]
	fn ortho_chain_corners_are_right_angles() {
		let mut c = Chain::default();
		for p in [[0.0, 0.0], [3.02, 0.1], [3.1, 2.07], [0.05, 1.95]] {
			assert_eq!(c.add_point(p, true), AddResult::Added);
		}
		for i in 1..3 {
			let (a, b, d) = (c.verts[i - 1], c.verts[i], c.verts[i + 1]);
			let dot = (b[0] - a[0]) * (d[0] - b[0]) + (b[1] - a[1]) * (d[1] - b[1]);
			assert!(dot.abs() < 1e-3, "corner {i}: dot {dot}");
		}
	}

	#[test]
	fn short_and_duplicate_points_are_rejected() {
		let mut c = Chain::default();
		assert_eq!(c.add_point([1.0, 1.0], true), AddResult::Added);
		assert_eq!(c.add_point([1.0, 1.0], true), AddResult::Rejected(Reject::TooClose)); // the same point
		assert_eq!(c.add_point([1.1, 1.0], true), AddResult::Rejected(Reject::TooClose)); // 0.1 m
		assert_eq!(c.add_point([1.14, 1.0], false), AddResult::Rejected(Reject::TooClose)); // just under the limit
		assert_eq!(c.add_point([1.31, 1.0], false), AddResult::Added);
		assert_eq!(c.verts.len(), 2);
		// the first corner again with only 2 corners is not a room
		assert_eq!(c.add_point([1.05, 1.0], false), AddResult::Rejected(Reject::TooClose));
		assert_eq!(c.close(true), Err(Reject::CannotClose));
	}

	#[test]
	fn closing_wall_too_short_is_refused() {
		let mut c = Chain::default();
		for p in [[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.2, 0.25]] {
			c.add_point(p, false);
		}
		// the last corner is 0.32 m from the first: closing works; a closer one does not
		assert!(c.verts.len() == 4);
		let mut d = Chain { verts: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 0.12]], ..Chain::default() };
		assert_eq!(d.close(true), Err(Reject::CannotClose));
		assert!(c.close(true).is_ok());
	}

	#[test]
	fn a_short_first_wall_does_not_turn_the_room() {
		// a ledge of 0.3 m touched first, 2 cm wrong: the old way turned the whole room by 4 degrees
		let real = [[0.0, 0.0], [0.0, 0.3], [4.6, 0.3], [4.6, 4.2], [-1.2, 4.2], [-1.2, 0.0]];
		let mut c = Chain::default();
		for (i, p) in real.iter().enumerate() {
			let e = if i == 1 { 0.02 } else { 0.0 };
			assert_eq!(c.add_point([p[0] + e, p[1]], true), AddResult::Added, "{i}");
		}
		assert_eq!(c.add_point([0.02, 0.02], true), AddResult::Closed);
		for (a, b) in c.verts.iter().zip(real) {
			assert!(dist(*a, b) < 0.025, "{a:?} {b:?}");
		}
	}

	#[test]
	fn closed_room_has_right_angles_everywhere() {
		let mut c = Chain::default();
		for p in [[0.02, -0.01], [4.01, 0.03], [3.98, 3.02], [-0.02, 2.97]] {
			c.add_point(p, true);
		}
		c.close(true).unwrap();
		for i in 0..4 {
			let (a, b, d) = (c.verts[(i + 3) % 4], c.verts[i], c.verts[(i + 1) % 4]);
			let dot = (b[0] - a[0]) * (d[0] - b[0]) + (b[1] - a[1]) * (d[1] - b[1]);
			assert!(dot.abs() < 1e-3, "corner {i}: {dot}");
		}
	}

	#[test]
	fn slanted_wall_stays_slanted() {
		let real = [[0.0, 0.0], [4.0, 0.0], [4.0, 2.0], [3.0, 3.0], [0.0, 3.0]];
		assert!(straighten(&real, true).iter().zip(real).all(|(a, b)| dist(*a, b) < 1e-4));
	}

	#[test]
	fn a_wall_through_another_is_refused() {
		let mut c = Chain::default();
		for p in [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [1.0, 2.0]] {
			assert_eq!(c.add_point(p, true), AddResult::Added);
		}
		assert_eq!(c.add_point([1.0, -2.0], true), AddResult::Rejected(Reject::Crosses));
		assert_eq!(c.verts.len(), 4);
	}

	#[test]
	fn undo_redo_every_action() {
		let mut c = Chain::default();
		let mut h = History::default();
		let act = |c: &mut Chain, h: &mut History, f: &dyn Fn(&mut Chain) -> bool| {
			let before = c.state();
			if f(c) {
				h.commit(before);
			}
		};
		for p in [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [0.0, 2.0]] {
			act(&mut c, &mut h, &|c| c.add_point(p, true) == AddResult::Added);
		}
		act(&mut c, &mut h, &|c| c.close(true).is_ok());
		act(&mut c, &mut h, &|c| {
			c.set_height(2.7);
			true
		});
		// a rejected point leaves no undo step
		act(&mut c, &mut h, &|c| c.add_point([0.0, 0.0], true) == AddResult::Added);
		assert!(c.closed && c.height == Some(2.7) && c.verts.len() == 4);
		assert!(h.undo(&mut c)); // height
		assert_eq!(c.height, None);
		assert!(h.undo(&mut c)); // close
		assert!(!c.closed && c.wall_count() == 3);
		assert!(h.undo(&mut c)); // corner 4
		assert_eq!(c.verts.len(), 3);
		assert!(h.redo(&mut c));
		assert_eq!(c.verts.len(), 4);
		assert!(h.redo(&mut c) && c.closed);
		assert!(h.redo(&mut c) && c.height == Some(2.7));
		assert!(!h.redo(&mut c));
		// a new action after undo drops the redo branch
		assert!(h.undo(&mut c));
		act(&mut c, &mut h, &|c| {
			c.set_height(2.4);
			true
		});
		assert!(!h.can_redo());
		while h.undo(&mut c) {}
		assert!(c.is_empty());
		assert!(!h.undo(&mut c));
	}

	#[test]
	fn moving_a_corner_moves_both_walls() {
		let mut c = square(true);
		c.close(true).unwrap();
		assert!(c.move_vertex(1, [3.5, -0.5]));
		let (a0, b0) = c.wall_ends(0).unwrap();
		let (a1, b1) = c.wall_ends(1).unwrap();
		assert_eq!(b0, [3.5, -0.5]);
		assert_eq!(a1, [3.5, -0.5]);
		assert!(dist(a0, [0.0, 0.0]) < 1e-4 && dist(b1, [3.0, 2.0]) < 1e-4);
		// the closing wall follows the first corner too
		assert!(c.move_vertex(0, [-0.5, 0.0]));
		assert_eq!(c.wall_ends(3).unwrap().1, [-0.5, 0.0]);
		// a move that makes a wall too short is refused
		assert!(!c.move_vertex(1, [3.0, 1.9]));
		assert_eq!(c.verts[1], [3.5, -0.5]);
		assert_eq!(c.nearest_vertex([3.4, -0.4], PICK_DIST), Some(1));
		assert_eq!(c.nearest_vertex([1.5, 1.0], PICK_DIST), None);
	}

	#[test]
	fn next_previews_close_and_snap() {
		let c = square(true);
		assert_eq!(c.next([0.1, 0.1], true), Next::Close);
		assert!(matches!(c.next([-2.0, 2.1], true), Next::Point(p) if (p[1] - 2.0).abs() < 0.06));
		// the wall in the preview is at a right angle to the one before it
		let mut e = c.clone();
		assert_eq!(e.add_point([-2.0, 2.1], true), AddResult::Added);
		let v = &e.verts;
		assert!(((v[3][0] - v[2][0]) * (v[2][0] - v[1][0]) + (v[3][1] - v[2][1]) * (v[2][1] - v[1][1])).abs() < 1e-3);
		let mut d = c.clone();
		d.close(true).unwrap();
		assert_eq!(d.next([1.0, 1.0], true), Next::None);
	}

	#[test]
	fn wall_pose_end_is_b() {
		let (pose, size) = wall_pose([1.0, 2.0], [-1.0, 5.0], 2.5).unwrap();
		let end = pose.transform_point3(Vec3::new(size[0], 0.0, 0.0));
		assert!((end.x + 1.0).abs() < 1e-4 && (end.z - 5.0).abs() < 1e-4);
		assert!(wall_pose([0.0, 0.0], [0.0, 0.0], 2.5).is_none());
	}

	#[test]
	fn old_json_without_chain_loads() {
		let c: Chain = serde_json::from_str("{}").unwrap();
		assert!(c.is_empty() && !c.closed && c.height.is_none());
	}

	// --- snap_ortho edge cases (drafted by the local coder model, checked by hand) ---
	#[test]
	fn snap_ortho_without_prev_only_rounds_length() {
		let r = snap_ortho(None, [0.0, 0.0], [0.0, 1.2345]);
		assert!((r[0]).abs() < 1e-3 && (r[1] - 1.23).abs() < 1e-3);
	}

	#[test]
	fn snap_ortho_small_deviation_snaps_to_right_angle() {
		// ~5.7 deg off 90 deg relative to a wall going +x
		let r = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [0.1, 1.0]);
		assert!(r[0].abs() < 1e-3 && (r[1] - 1.0).abs() < 1e-3);
	}

	#[test]
	fn snap_ortho_large_deviation_does_not_snap() {
		// ~11.3 deg off: keeps its own angle
		let r = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [0.2, 1.0]);
		assert!((r[0] - 0.2).abs() < 2e-3 && (r[1] - 1.0).abs() < 2e-3);
	}

	#[test]
	fn snap_ortho_negative_side_snaps_to_minus_90() {
		let r = snap_ortho(Some([1.0, 0.0]), [0.0, 0.0], [-0.1, -1.0]);
		assert!(r[0].abs() < 1e-3 && (r[1] + 1.0).abs() < 1e-3);
	}

	#[test]
	fn snap_ortho_zero_length_returns_target() {
		let r = snap_ortho(Some([1.0, 0.0]), [0.5, 0.5], [0.5, 0.5]);
		assert!((r[0] - 0.5).abs() < 1e-6 && (r[1] - 0.5).abs() < 1e-6);
	}
}
