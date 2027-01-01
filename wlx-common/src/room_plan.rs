//! «Кімната»: pure planning logic for the overlays of the room faces (no OpenXR, no GPU).
//!
//! Every overlay is a swapchain texture in the runtime, so they must never pile up: one overlay per face is
//! created once and reused, live-preview "ghosts" share a small fixed pool, a deleted thing is really removed,
//! and the total is capped. The renderer-side code (`wayvr/src/overlays/room.rs`) only executes the actions.

use std::collections::HashMap;

/// (item id, face index); ghosts use `(GHOST_BASE + pool slot, 0)`
pub type Key = (u32, usize);

/// hard cap of room overlays alive at once (the runtime runs out of swapchains far beyond that)
pub const MAX_ROOM_OVERLAYS: usize = 48;
/// live-preview overlays (a fixed pool that is reused)
pub const GHOST_POOL: usize = 8;
/// texture proportions may drift this much (relative) before the overlay is rebuilt
pub const ASPECT_TOL: f32 = 0.005;
/// a face is rebuilt at most this often (frames)
pub const REBUILD_COOLDOWN: u64 = 45;
/// a face nobody is near is dropped after this many frames
pub const IDLE_FRAMES: u64 = 60 * 30;
/// at most this many overlays are created / rebuilt per frame (spreads the cost)
pub const MAX_BUILDS_PER_FRAME: usize = 2;
/// failed creation is not retried for this many frames
pub const FAIL_BACKOFF: u64 = 120;

/// the preview aspect is snapped to powers of this (so a growing line does not change the texture every frame)
const PREVIEW_STEP: f32 = 1.3;
const PREVIEW_LONG_SIDE: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
	pub cols: usize,
	pub rows: usize,
	/// texture width / height
	pub aspect: f32,
	/// what is baked into the texture besides the grid: pattern and line thickness (`Style::look_key`)
	pub look: u32,
}

impl Shape {
	pub fn same(&self, other: &Shape) -> bool {
		self.cols == other.cols && self.rows == other.rows && self.look == other.look && (self.aspect / other.aspect - 1.0).abs() <= ASPECT_TOL
	}
}

/// Dimensions (metres) of the texture a preview face of `width` x `height` uses: the aspect snapped to a
/// geometric ladder, the longer side fixed. The overlay is scaled to the real size, so the picture is only
/// a few percent off, but the texture stays the same while a line grows.
pub fn preview_dims(width: f32, height: f32) -> (f32, f32) {
	let a = width.max(0.01) / height.max(0.01);
	let q = (a.ln() / PREVIEW_STEP.ln()).round().clamp(-14.0, 14.0);
	let a = PREVIEW_STEP.powf(q);
	if a >= 1.0 {
		(PREVIEW_LONG_SIDE, PREVIEW_LONG_SIDE / a)
	} else {
		(PREVIEW_LONG_SIDE * a, PREVIEW_LONG_SIDE)
	}
}

/// Which pool slot each wanted preview shape uses. A slot that already holds the same shape is kept
/// (nothing is rebuilt), the rest take free slots, empty ones first. Shapes that do not fit get `None`.
pub fn assign_slots(slots: &[Option<Shape>], want: &[Shape]) -> Vec<Option<usize>> {
	let mut taken = vec![false; slots.len()];
	let mut out = vec![None; want.len()];
	for (i, w) in want.iter().enumerate() {
		if let Some(s) = (0..slots.len()).find(|s| !taken[*s] && slots[*s].is_some_and(|o| o.same(w))) {
			taken[s] = true;
			out[i] = Some(s);
		}
	}
	for (i, _) in want.iter().enumerate() {
		if out[i].is_some() {
			continue;
		}
		let free = (0..slots.len()).find(|s| !taken[*s] && slots[*s].is_none()).or_else(|| (0..slots.len()).find(|s| !taken[*s]));
		if let Some(s) = free {
			taken[s] = true;
			out[i] = Some(s);
		}
	}
	out
}

#[derive(Clone, Copy, Debug)]
pub struct Want {
	pub key: Key,
	pub shape: Shape,
	/// something is near it (or it is a preview): the overlay must exist now
	pub wanted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
	/// make a new overlay for this face
	Create(Key),
	/// the grid changed: the old overlay is removed (swapchain freed) and a new one is made
	Rebuild(Key),
	/// remove the overlay for good
	Remove(Key),
}

struct Live {
	shape: Shape,
	built_at: u64,
	last_wanted: u64,
}

#[derive(Default)]
pub struct Planner {
	live: HashMap<Key, Live>,
	backoff: HashMap<Key, u64>,
	/// creations refused because of the cap (for the log)
	pub denied: u64,
}

impl Planner {
	pub fn len(&self) -> usize {
		self.live.len()
	}

	pub fn is_empty(&self) -> bool {
		self.live.is_empty()
	}

	pub fn shape(&self, key: &Key) -> Option<Shape> {
		self.live.get(key).map(|l| l.shape)
	}

	pub fn contains(&self, key: &Key) -> bool {
		self.live.contains_key(key)
	}

	/// the caller could not build the overlay: forget it and wait a while before the next try
	pub fn failed(&mut self, key: Key, frame: u64) {
		self.live.remove(&key);
		self.backoff.insert(key, frame + FAIL_BACKOFF);
	}

	/// everything the caller must remove (exit, room switched off)
	pub fn drain_all(&mut self) -> Vec<Key> {
		self.backoff.clear();
		self.live.drain().map(|(k, _)| k).collect()
	}

	/// `wants` is the whole desired set of faces for this frame. Returns the actions to run, removals first.
	pub fn plan(&mut self, frame: u64, wants: &[Want], limit: usize) -> Vec<Act> {
		let mut acts = Vec::new();

		// things that are gone from the room: really remove them
		let gone: Vec<Key> = self.live.keys().filter(|k| !wants.iter().any(|w| w.key == **k)).copied().collect();
		for k in gone {
			self.live.remove(&k);
			acts.push(Act::Remove(k));
		}
		// nobody was near for a long time: free the texture
		let idle: Vec<Key> = self.live.iter().filter(|(_, l)| frame.saturating_sub(l.last_wanted) > IDLE_FRAMES).map(|(k, _)| *k).collect();
		for k in idle {
			self.live.remove(&k);
			acts.push(Act::Remove(k));
		}
		self.backoff.retain(|_, until| *until > frame);

		let mut builds = 0;
		for w in wants {
			if let Some(l) = self.live.get_mut(&w.key) {
				if w.wanted {
					l.last_wanted = frame;
				}
				if w.wanted && !l.shape.same(&w.shape) && frame.saturating_sub(l.built_at) >= REBUILD_COOLDOWN && builds < MAX_BUILDS_PER_FRAME {
					l.shape = w.shape;
					l.built_at = frame;
					builds += 1;
					acts.push(Act::Rebuild(w.key));
				}
			} else if w.wanted && builds < MAX_BUILDS_PER_FRAME && !self.backoff.contains_key(&w.key) {
				if self.live.len() >= limit {
					self.denied += 1;
					continue;
				}
				self.live.insert(w.key, Live { shape: w.shape, built_at: frame, last_wanted: frame });
				builds += 1;
				acts.push(Act::Create(w.key));
			}
		}
		acts
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn shape(cols: usize, rows: usize, aspect: f32) -> Shape {
		Shape { cols, rows, aspect, look: 0 }
	}

	fn want(key: Key, shape: Shape, wanted: bool) -> Want {
		Want { key, shape, wanted }
	}

	fn count(acts: &[Act], f: impl Fn(&Act) -> bool) -> usize {
		acts.iter().filter(|a| f(a)).count()
	}

	#[test]
	fn same_face_is_created_once() {
		let mut p = Planner::default();
		let w = [want((1, 0), shape(8, 4, 2.0), true)];
		assert_eq!(p.plan(0, &w, MAX_ROOM_OVERLAYS), vec![Act::Create((1, 0))]);
		for f in 1..1000 {
			assert!(p.plan(f, &w, MAX_ROOM_OVERLAYS).is_empty());
		}
		assert_eq!(p.len(), 1);
	}

	#[test]
	fn growing_preview_line_does_not_create_per_frame() {
		// a line drawn with the hand grows by 4 cm per frame for 10 s at 90 fps
		let mut p = Planner::default();
		let mut builds = 0;
		let mut len = 0.3f32;
		for f in 0..900u64 {
			len += 0.0015;
			let (pw, ph) = preview_dims(len, 0.04);
			let g = crate::room::face_grid(pw, ph);
			let s = shape(g.cols, g.rows, g.aspect);
			let acts = p.plan(f, &[want((1_000_000, 0), s, true)], MAX_ROOM_OVERLAYS);
			builds += count(&acts, |a| matches!(a, Act::Create(_) | Act::Rebuild(_)));
			assert_eq!(count(&acts, |a| matches!(a, Act::Remove(_))), 0);
		}
		assert_eq!(p.len(), 1, "one overlay for the whole drawing");
		assert!(builds <= 12, "texture rebuilt {builds} times (ladder steps only)");
	}

	#[test]
	fn rebuild_waits_for_cooldown() {
		let mut p = Planner::default();
		p.plan(0, &[want((1, 0), shape(4, 4, 1.0), true)], 48);
		let acts = p.plan(1, &[want((1, 0), shape(5, 4, 1.25), true)], 48);
		assert!(acts.is_empty());
		let acts = p.plan(REBUILD_COOLDOWN, &[want((1, 0), shape(5, 4, 1.25), true)], 48);
		assert_eq!(acts, vec![Act::Rebuild((1, 0))]);
		assert_eq!(p.len(), 1);
	}

	#[test]
	fn style_change_rebuilds_the_same_overlay_after_cooldown() {
		// the look is part of the shape: one overlay is replaced, never added
		let mut p = Planner::default();
		let dots = Shape { look: 3 * 16 + 2, ..shape(4, 4, 1.0) };
		p.plan(0, &[want((1, 0), shape(4, 4, 1.0), true)], 48);
		assert!(p.plan(1, &[want((1, 0), dots, true)], 48).is_empty());
		assert_eq!(p.plan(REBUILD_COOLDOWN, &[want((1, 0), dots, true)], 48), vec![Act::Rebuild((1, 0))]);
		assert_eq!(p.len(), 1);
		assert!(p.plan(REBUILD_COOLDOWN + 1, &[want((1, 0), dots, true)], 48).is_empty());
	}

	#[test]
	fn deleted_thing_is_removed_and_can_come_back() {
		let mut p = Planner::default();
		let a = want((7, 0), shape(2, 2, 1.0), true);
		p.plan(0, &[a], 48);
		assert_eq!(p.plan(1, &[], 48), vec![Act::Remove((7, 0))]);
		assert_eq!(p.len(), 0);
		assert_eq!(p.plan(2, &[a], 48), vec![Act::Create((7, 0))]);
	}

	#[test]
	fn idle_face_is_dropped_but_not_before() {
		let mut p = Planner::default();
		p.plan(0, &[want((1, 0), shape(2, 2, 1.0), true)], 48);
		let idle = [want((1, 0), shape(2, 2, 1.0), false)];
		assert!(p.plan(IDLE_FRAMES, &idle, 48).is_empty());
		assert_eq!(p.plan(IDLE_FRAMES + 1, &idle, 48), vec![Act::Remove((1, 0))]);
	}

	#[test]
	fn unwanted_faces_are_not_created() {
		let mut p = Planner::default();
		let w: Vec<Want> = (0..100).map(|i| want((i, 0), shape(2, 2, 1.0), false)).collect();
		assert!(p.plan(0, &w, 48).is_empty());
		assert!(p.is_empty());
	}

	#[test]
	fn hard_cap_is_never_exceeded() {
		let mut p = Planner::default();
		let w: Vec<Want> = (0..500).map(|i| want((i, 0), shape(2, 2, 1.0), true)).collect();
		for f in 0..400 {
			p.plan(f, &w, MAX_ROOM_OVERLAYS);
			assert!(p.len() <= MAX_ROOM_OVERLAYS);
		}
		assert_eq!(p.len(), MAX_ROOM_OVERLAYS);
		assert!(p.denied > 0);
	}

	#[test]
	fn builds_per_frame_are_limited() {
		let mut p = Planner::default();
		let w: Vec<Want> = (0..10).map(|i| want((i, 0), shape(2, 2, 1.0), true)).collect();
		assert_eq!(p.plan(0, &w, 48).len(), MAX_BUILDS_PER_FRAME);
		for f in 1..6 {
			p.plan(f, &w, 48);
		}
		assert_eq!(p.len(), 10);
	}

	#[test]
	fn failed_build_backs_off() {
		let mut p = Planner::default();
		let w = [want((1, 0), shape(2, 2, 1.0), true)];
		p.plan(0, &w, 48);
		p.failed((1, 0), 0);
		assert!(p.plan(1, &w, 48).is_empty());
		assert_eq!(p.plan(FAIL_BACKOFF + 1, &w, 48), vec![Act::Create((1, 0))]);
	}

	#[test]
	fn ghost_pool_reuses_slots() {
		let a = shape(6, 1, 8.0);
		let b = shape(4, 4, 1.0);
		let c = shape(2, 2, 1.0);
		// first frame: empty pool
		let s = assign_slots(&vec![None; GHOST_POOL], &[a, b]);
		assert_eq!(s, vec![Some(0), Some(1)]);
		let mut slots = vec![None; GHOST_POOL];
		slots[0] = Some(a);
		slots[1] = Some(b);
		// order swapped and a new one appears: matching slots are kept, nothing is rebuilt
		let s = assign_slots(&slots, &[b, a, c]);
		assert_eq!(s, vec![Some(1), Some(0), Some(2)]);
		// a ghost disappears: its slot is free, the other keeps its slot
		let s = assign_slots(&slots, &[b]);
		assert_eq!(s, vec![Some(1)]);
	}

	#[test]
	fn ghost_pool_is_bounded() {
		let slots = vec![None; GHOST_POOL];
		let want: Vec<Shape> = (0..50).map(|_| shape(2, 2, 1.0)).collect();
		let s = assign_slots(&slots, &want);
		assert_eq!(s.iter().flatten().count(), GHOST_POOL);
		let mut used: Vec<usize> = s.iter().flatten().copied().collect();
		used.sort();
		used.dedup();
		assert_eq!(used.len(), GHOST_POOL, "no slot used twice");
	}

	#[test]
	fn preview_dims_snap_to_ladder() {
		assert_eq!(preview_dims(2.0, 1.0), preview_dims(2.05, 1.0));
		let (w, h) = preview_dims(3.0, 0.04);
		assert!(w > h && (w / h) > 20.0);
		let (w, h) = preview_dims(0.5, 2.0);
		assert!(h > w);
	}

	#[test]
	fn pool_of_ghosts_over_a_drawing_is_stable() {
		// a hand moves; ghosts (line + marker) are mapped to the pool every frame: nothing is created after the start
		let mut p = Planner::default();
		let mut slots: Vec<Option<Shape>> = vec![None; GHOST_POOL];
		let mut total_builds = 0;
		for f in 0..2000u64 {
			let len = 0.5 + (f as f32) * 0.002;
			let want_shapes: Vec<Shape> = [preview_dims(len, 0.04), preview_dims(0.14, 0.14), preview_dims(len, 2.4)]
				.iter()
				.map(|(w, h)| {
					let g = crate::room::face_grid(*w, *h);
					shape(g.cols, g.rows, g.aspect)
				})
				.collect();
			let assigned = assign_slots(&slots, &want_shapes);
			let mut wants = Vec::new();
			for (s, a) in want_shapes.iter().zip(&assigned) {
				if let Some(slot) = a {
					wants.push(want((1_000_000 + *slot as u32, 0), *s, true));
				}
			}
			for a in p.plan(f, &wants, MAX_ROOM_OVERLAYS) {
				if matches!(a, Act::Create(_) | Act::Rebuild(_)) {
					total_builds += 1;
				}
			}
			slots = (0..GHOST_POOL).map(|i| p.shape(&(1_000_000 + i as u32, 0))).collect();
			assert!(p.len() <= 3);
		}
		assert!(total_builds <= 30, "{total_builds} builds in 2000 frames");
	}
}
