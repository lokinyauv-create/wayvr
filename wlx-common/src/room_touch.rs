//! «Кімната»: may a touch of a controller be trusted?
//!
//! When the base stations lose a controller, its position is guessed from the motion sensors and runs away
//! by metres in a few seconds, and it jumps when the stations see it again. A corner saved at such a moment
//! is wrong. Every hand keeps its last positions here; a touch counts only when the hand was really seen
//! and held still. The point is taken from just BEFORE the press: pulling the trigger jerks the hand.
//!
//! Pure logic, the time is passed in as seconds. Created with Claude (AI).

use std::collections::VecDeque;

use glam::Vec3A;

/// the hand must have been seen without a break for this long
pub const SEEN_FOR_S: f64 = 0.25;
/// the samples of a touch: from this long before the press ...
const FROM_S: f64 = 0.16;
/// ... until this long before it
const UNTIL_S: f64 = 0.03;
/// the hand may wander this much (metres) in that time
pub const STILL_M: f32 = 0.03;
/// faster than this is a jump of the tracking, not a hand (m/s)
const JUMP_SPEED: f32 = 8.0;
/// a jump shorter than this is noise (metres)
const JUMP_MIN_M: f32 = 0.06;
const KEEP_S: f64 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shaky {
	/// the base stations do not see the controller (or have only just found it again)
	NotSeen,
	/// the hand was moving
	Moving,
}

#[derive(Clone, Debug, Default)]
pub struct TouchFilter {
	samples: VecDeque<(f64, Vec3A)>,
	/// since when the hand is seen without a break or a jump
	seen_since: Option<f64>,
}

impl TouchFilter {
	pub const fn new() -> Self {
		Self { samples: VecDeque::new(), seen_since: None }
	}

	/// Every frame. `seen`: the position is really measured, not guessed
	pub fn push(&mut self, t: f64, pos: Vec3A, seen: bool) {
		if !seen || !pos.is_finite() {
			self.samples.clear();
			self.seen_since = None;
			return;
		}
		if let Some((lt, lp)) = self.samples.back() {
			let d = lp.distance(pos);
			let dt = ((t - lt) as f32).max(1e-3);
			if d > JUMP_MIN_M && d / dt > JUMP_SPEED {
				self.samples.clear();
				self.seen_since = None;
			}
		}
		self.seen_since.get_or_insert(t);
		self.samples.push_back((t, pos));
		while self.samples.front().is_some_and(|(s, _)| t - s > KEEP_S) {
			self.samples.pop_front();
		}
	}

	/// Is the position of the hand good at `t`?
	pub fn good(&self, t: f64) -> bool {
		self.seen_since.is_some_and(|s| t - s >= SEEN_FOR_S)
	}

	/// The point of a touch pressed at `t`
	pub fn touch(&self, t: f64) -> Result<Vec3A, Shaky> {
		if !self.good(t) {
			return Err(Shaky::NotSeen);
		}
		let w: Vec<Vec3A> = self.samples.iter().filter(|(s, _)| (t - FROM_S..=t - UNTIL_S).contains(s)).map(|(_, p)| *p).collect();
		// a very low frame rate: the last sample is all there is
		let Some(&last) = w.last().or(self.samples.back().map(|(_, p)| p)) else { return Err(Shaky::NotSeen) };
		if w.len() < 3 {
			return Ok(last);
		}
		let med = median(&w);
		if w.iter().any(|p| p.distance(med) > STILL_M) {
			return Err(Shaky::Moving);
		}
		Ok(med)
	}
}

fn median(w: &[Vec3A]) -> Vec3A {
	let axis = |i: usize| {
		let mut v: Vec<f32> = w.iter().map(|p| p[i]).collect();
		v.sort_by(f32::total_cmp);
		let n = v.len();
		if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) * 0.5 }
	};
	Vec3A::new(axis(0), axis(1), axis(2))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run(f: &mut TouchFilter, from: f64, to: f64, seen: bool, pos: impl Fn(f64) -> Vec3A) -> f64 {
		let mut t = from;
		while t < to {
			f.push(t, pos(t), seen);
			t += 1.0 / 90.0;
		}
		t
	}

	#[test]
	fn still_hand_counts() {
		let mut f = TouchFilter::new();
		let t = run(&mut f, 0.0, 1.0, true, |_| Vec3A::X);
		assert!(f.touch(t).unwrap().distance(Vec3A::X) < 1e-6);
	}

	#[test]
	fn the_jerk_of_the_trigger_is_not_in_the_point() {
		let mut f = TouchFilter::new();
		let t = run(&mut f, 0.0, 1.0, true, |t| if t > 0.98 { Vec3A::new(1.02, 0.0, 0.0) } else { Vec3A::X });
		assert!(f.touch(t).unwrap().distance(Vec3A::X) < 1e-4);
	}

	#[test]
	fn guessed_position_is_refused_and_so_is_the_first_moment_after() {
		let mut f = TouchFilter::new();
		let t = run(&mut f, 0.0, 1.0, true, |_| Vec3A::X);
		let t = run(&mut f, t, t + 0.3, false, |_| Vec3A::X);
		assert_eq!(f.touch(t), Err(Shaky::NotSeen));
		let t = run(&mut f, t, t + 0.1, true, |_| Vec3A::X);
		assert_eq!(f.touch(t), Err(Shaky::NotSeen));
		let t = run(&mut f, t, t + 0.3, true, |_| Vec3A::X);
		assert!(f.touch(t).is_ok());
	}

	#[test]
	fn a_jump_or_a_moving_hand_is_refused() {
		let mut f = TouchFilter::new();
		let t = run(&mut f, 0.0, 1.0, true, |t| if t > 0.95 { Vec3A::new(1.5, 0.0, 0.0) } else { Vec3A::X });
		assert_eq!(f.touch(t), Err(Shaky::NotSeen));
		let mut f = TouchFilter::new();
		let t = run(&mut f, 0.0, 1.0, true, |t| Vec3A::X * t as f32);
		assert_eq!(f.touch(t), Err(Shaky::Moving));
	}
}
