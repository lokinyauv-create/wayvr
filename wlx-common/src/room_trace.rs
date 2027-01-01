//! «Обвести»: walls drawn in one go. The trigger is held and the controller goes along the walls, the way the
//! room setup of SteamVR does it; here the line becomes straight walls with sharp corners.
//!
//! Where the base stations do not see the controller nothing is drawn. When it is seen again, the two walls on
//! either side are made longer until they meet (a corner in a dead zone), or joined by a straight one.
//!
//! Pure logic, the time is passed in as seconds. Created with Claude (AI).

use crate::room_chain::{MIN_WALL, P};

const STEP: f32 = 0.04;
/// the newest samples wait this long: a controller that is being lost runs away a moment before it is said to be lost
const TRUST_S: f64 = 0.12;
/// a wobble of the hand up to this is still a straight wall
const TOL: f32 = 0.10;
/// a cut corner / a ledge is shorter than this
const SHORT: f32 = 0.35;
/// parts nearer than this were not really interrupted
const SMALL_GAP: f32 = 0.3;
/// back this near the start: the room is complete
pub const BACK: f32 = 0.3;
/// a line that ends this near its start closes the room
const LOOP: f32 = 0.6;
const LOOP_LENGTH: f32 = 3.0;
const LOOP_AREA: f32 = 1.0;

fn sub(a: P, b: P) -> P {
	[a[0] - b[0], a[1] - b[1]]
}
fn dot(a: P, b: P) -> f32 {
	a[0] * b[0] + a[1] * b[1]
}
fn cross(a: P, b: P) -> f32 {
	a[0] * b[1] - a[1] * b[0]
}
fn dist(a: P, b: P) -> f32 {
	(a[0] - b[0]).hypot(a[1] - b[1])
}
fn along(a: P, d: P, t: f32) -> P {
	[a[0] + d[0] * t, a[1] + d[1] * t]
}

/// a point and a direction of length 1
#[derive(Clone, Copy, Debug)]
struct Line {
	at: P,
	dir: P,
}

impl Line {
	fn between(a: P, b: P) -> Option<Self> {
		let l = dist(a, b);
		(l > 1e-3).then(|| Self { at: a, dir: [(b[0] - a[0]) / l, (b[1] - a[1]) / l] })
	}
	/// the straight line that fits the points best, running from the first to the last
	fn fit(p: &[P]) -> Option<Self> {
		let way = Self::between(*p.first()?, *p.last()?)?;
		if p.len() < 4 {
			return Some(way);
		}
		let n = p.len() as f32;
		let mid = [p.iter().map(|q| q[0]).sum::<f32>() / n, p.iter().map(|q| q[1]).sum::<f32>() / n];
		let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
		for q in p {
			let d = sub(*q, mid);
			xx += d[0] * d[0];
			xy += d[0] * d[1];
			yy += d[1] * d[1];
		}
		let a = 0.5 * (2.0 * xy).atan2(xx - yy);
		let mut dir = [a.cos(), a.sin()];
		if dot(dir, way.dir) < 0.0 {
			dir = [-dir[0], -dir[1]];
		}
		Some(Self { at: mid, dir })
	}
	fn nearest(&self, p: P) -> P {
		along(self.at, self.dir, dot(sub(p, self.at), self.dir))
	}
	/// where they meet, if the angle between them is at least `deg`
	fn meet(&self, o: &Self, deg: f32) -> Option<P> {
		let c = cross(self.dir, o.dir);
		(c.abs() >= deg.to_radians().sin()).then(|| along(self.at, self.dir, cross(sub(o.at, self.at), o.dir) / c))
	}
	fn turn(&self, o: &Self) -> f32 {
		cross(self.dir, o.dir).atan2(dot(self.dir, o.dir)).abs().to_degrees()
	}
}

/// Douglas-Peucker: the numbers of the points where the line bends
fn bends(p: &[P], from: usize, to: usize, out: &mut Vec<usize>) {
	let base = Line::between(p[from], p[to]);
	let off = |i: usize| base.map_or_else(|| dist(p[i], p[from]), |l| cross(l.dir, sub(p[i], l.at)).abs());
	if let Some(worst) = (from + 1..to).max_by(|a, b| off(*a).total_cmp(&off(*b)))
		&& off(worst) > TOL
	{
		bends(p, from, worst, out);
		out.push(worst);
		bends(p, worst, to, out);
	}
}

/// One unbroken line of the hand -> the ends of straight walls
fn walls(p: &[P]) -> Vec<P> {
	if p.len() < 3 {
		return p.to_vec();
	}
	let last = p.len() - 1;
	let mut at = vec![0];
	bends(p, 0, last, &mut at);
	at.push(last);
	// the straight pieces: a line through the middle of the points (at the bends the hand goes round the corner)
	let mut pieces: Vec<(Line, usize, usize)> = at
		.windows(2)
		.filter_map(|w| {
			let cut = (w[1] - w[0]) / 7;
			Some((Line::fit(&p[w[0] + cut..=w[1] - cut])?, w[0], w[1]))
		})
		.collect();
	// a short slanting piece between two walls is only the hand going round their corner
	let mut i = 1;
	while i + 1 < pieces.len() {
		let (_, a, b) = pieces[i];
		let mid = along(p[a], sub(p[b], p[a]), 0.5);
		let corner = pieces[i - 1].0.meet(&pieces[i + 1].0, 30.0);
		if dist(p[a], p[b]) < SHORT && corner.is_some_and(|c| dist(c, mid) < SHORT) {
			pieces.remove(i);
		} else {
			i += 1;
		}
	}
	let (Some(first), Some(end)) = (pieces.first(), pieces.last()) else { return vec![p[0], p[last]] };
	let mut out = vec![first.0.nearest(p[0])];
	for w in pieces.windows(2) {
		if w[0].0.turn(&w[1].0) < 8.0 {
			continue;
		}
		let bend = p[w[0].2];
		out.push(w[0].0.meet(&w[1].0, 15.0).filter(|c| dist(*c, bend) < 0.45).unwrap_or(bend));
	}
	out.push(end.0.nearest(p[last]));
	out
}

/// `next` goes on where `line` has stopped. `exact`: the last corner of `line` was touched on purpose
fn join(line: &mut Vec<P>, next: &[P], exact: bool) {
	let (Some(&e), Some(&s)) = (line.last(), next.first()) else {
		line.extend(next);
		return;
	};
	let gap = dist(e, s);
	if line.len() >= 2
		&& next.len() >= 2
		&& let (Some(a), Some(b)) = (Line::between(line[line.len() - 2], e), Line::between(s, next[1]))
	{
		if let Some(x) = a.meet(&b, 30.0) {
			// both walls are only made longer, never turned back
			if dot(sub(x, e), a.dir) > -SHORT && dot(sub(s, x), b.dir) > -SHORT && dist(x, e).max(dist(x, s)) < gap + SHORT {
				if !(exact && dist(x, e) < SHORT) {
					*line.last_mut().unwrap() = x;
				}
				line.extend(&next[1..]);
				return;
			}
		} else if !exact && a.turn(&b) < 12.0 && cross(a.dir, sub(s, e)).abs() < 0.1 + gap * 0.1 {
			// the same wall goes on
			line.pop();
			line.extend(&next[1..]);
			return;
		}
	}
	line.extend(if gap < SMALL_GAP { &next[1..] } else { next });
}

fn no_short(p: Vec<P>) -> Vec<P> {
	let mut out: Vec<P> = Vec::new();
	for q in p {
		if out.last().is_none_or(|l| dist(*l, q) >= MIN_WALL) {
			out.push(q);
		}
	}
	out
}

pub fn area(p: &[P]) -> f32 {
	(0..p.len()).map(|i| cross(p[i], p[(i + 1) % p.len()])).sum::<f32>().abs() * 0.5
}

/// The corners of the closed room, if the line came back to where it began (`far`: made to close from anywhere
/// its last and first wall meet)
pub fn closed(p: &[P], far: bool) -> Option<Vec<P>> {
	let n = p.len();
	if n < 4 {
		return None;
	}
	let (s, e) = (p[0], p[n - 1]);
	let gap = dist(s, e);
	if !far && gap > LOOP {
		return None;
	}
	let (a, b) = (Line::between(p[n - 2], e)?, Line::between(s, p[1])?);
	let inner = &p[1..n - 1];
	let mut out = Vec::new();
	if let Some(x) = a.meet(&b, 30.0).filter(|x| {
		let reach = if gap > LOOP { gap + SHORT } else { LOOP + SHORT };
		dist(*x, s).max(dist(*x, e)) < reach && dot(sub(*x, e), a.dir) > -LOOP - SHORT && dot(sub(s, *x), b.dir) > -LOOP - SHORT
	}) {
		out.push(x);
		out.extend(inner);
	} else if a.turn(&b) < 20.0 && cross(a.dir, sub(s, e)).abs() < 0.3 && inner.len() >= 3 {
		// begun in the middle of a wall: that is no corner
		out.extend(inner);
	} else if gap <= LOOP {
		out.extend(&p[..n - 1]);
	} else {
		return None;
	}
	(out.len() >= 3 && area(&out) > LOOP_AREA).then_some(out)
}

/// The line that is being drawn
#[derive(Clone, Debug, Default)]
pub struct Trace {
	/// stretches without a break
	parts: Vec<Vec<P>>,
	fresh: Vec<(f64, P)>,
	seen: bool,
}

impl Trace {
	/// Every frame while the trigger is held; None = the stations do not see the controller
	pub fn push(&mut self, t: f64, p: Option<P>) {
		let Some(p) = p else {
			self.fresh.clear();
			self.seen = false;
			return;
		};
		if !self.seen {
			self.seen = true;
			self.parts.push(Vec::new());
		}
		self.fresh.push((t, p));
		while self.fresh.first().is_some_and(|f| t - f.0 >= TRUST_S) {
			let (_, q) = self.fresh.remove(0);
			self.keep(q);
		}
	}

	fn keep(&mut self, q: P) {
		if let Some(l) = self.parts.last_mut()
			&& l.last().is_none_or(|o| dist(*o, q) >= STEP)
		{
			l.push(q);
		}
	}

	pub fn is_seen(&self) -> bool {
		self.seen
	}

	/// the trigger was let go: the newest samples are good
	pub fn finish(&mut self) {
		for (_, q) in std::mem::take(&mut self.fresh) {
			self.keep(q);
		}
	}

	fn whole(&self) -> Vec<Vec<P>> {
		let mut out: Vec<Vec<P>> = Vec::new();
		for p in self.parts.iter().filter(|p| !p.is_empty()) {
			match out.last_mut() {
				Some(l) if dist(*l.last().unwrap(), p[0]) < SMALL_GAP => l.extend(p),
				_ => out.push(p.clone()),
			}
		}
		out
	}

	/// the longest stretch the stations did not see, metres
	pub fn blind(&self) -> f32 {
		self.whole().windows(2).map(|w| dist(*w[0].last().unwrap(), w[1][0])).fold(0.0, f32::max)
	}

	pub fn length(&self) -> f32 {
		self.parts.iter().flat_map(|p| p.windows(2)).map(|w| dist(w[0], w[1])).sum()
	}

	/// All corners: those that are there already, then this line
	pub fn corners(&self, before: &[P]) -> Vec<P> {
		let mut mine = Vec::new();
		for p in self.whole() {
			join(&mut mine, &walls(&p), false);
		}
		let mut out = before.to_vec();
		join(&mut out, &mine, true);
		no_short(out)
	}

	/// Is the hand back where the room began?
	pub fn came_back(&self, before: &[P]) -> bool {
		let parts = self.whole();
		let (Some(&start), Some(&now)) = (before.first().or(parts.first().and_then(|p| p.first())), parts.last().and_then(|p| p.last())) else { return false };
		if dist(start, now) > BACK || !self.seen {
			return false;
		}
		let line: Vec<P> = before.iter().copied().chain(parts.into_iter().flatten()).collect();
		line.windows(2).map(|w| dist(w[0], w[1])).sum::<f32>() > LOOP_LENGTH && area(&line) > LOOP_AREA
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// goes round the points at 0.8 m/s, 90 times a second, with a wobble of 3 cm and rounded corners
	fn walk(way: &[P], blind: impl Fn(P) -> bool) -> Trace {
		let mut t = Trace::default();
		let mut time = 0.0_f64;
		let mut smooth = way[0];
		for w in way.windows(2) {
			let n = (dist(w[0], w[1]) / 0.8 * 90.0) as usize;
			for i in 0..=n {
				let p = along(w[0], sub(w[1], w[0]), i as f32 / n as f32);
				smooth = along(smooth, sub(p, smooth), 0.12);
				time += 1.0 / 90.0;
				let k = (time * 5.0).sin() as f32 * 0.03;
				let q = [smooth[0] + k, smooth[1] - k];
				t.push(time, (!blind(q)).then_some(q));
			}
		}
		t
	}

	fn is(got: &[P], want: &[P], by: f32) {
		assert_eq!(got.len(), want.len(), "{got:?}");
		for w in want {
			assert!(got.iter().any(|g| dist(*g, *w) < by), "{w:?} is not in {got:?}");
		}
	}

	const ROOM: [P; 4] = [[0.0, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0]];
	/// begun in the middle of the first wall, all the way round
	const ROUND: [P; 6] = [[1.5, 0.0], [4.0, 0.0], [4.0, 3.0], [0.0, 3.0], [0.0, 0.0], [1.45, 0.0]];

	#[test]
	fn once_round_the_room() {
		let mut t = walk(&ROUND, |_| false);
		assert!(t.came_back(&[]));
		t.finish();
		is(&closed(&t.corners(&[]), false).unwrap(), &ROOM, 0.12);
		assert!(t.blind() < 0.01);
	}

	#[test]
	fn a_corner_nobody_sees() {
		let mut t = walk(&ROUND, |p| dist(p, [4.0, 3.0]) < 0.9);
		t.finish();
		assert!(t.blind() > 0.9);
		is(&closed(&t.corners(&[]), false).unwrap(), &ROOM, 0.15);
	}

	#[test]
	fn the_middle_of_a_wall_nobody_sees() {
		let mut t = walk(&ROUND, |p| dist(p, [2.0, 3.0]) < 0.8);
		t.finish();
		is(&closed(&t.corners(&[]), false).unwrap(), &ROOM, 0.15);
	}

	#[test]
	fn let_go_and_go_on() {
		let mut a = walk(&ROUND[..3], |_| false);
		a.finish();
		let first = a.corners(&[]);
		assert!(closed(&first, false).is_none());
		// (goes on a little further, round the corner)
		let mut b = walk(&[[3.6, 3.0], [0.0, 3.0], [0.0, 0.0], [1.5, 0.0]], |_| false);
		assert!(b.came_back(&first));
		b.finish();
		is(&closed(&b.corners(&first), false).unwrap(), &ROOM, 0.15);
	}

	#[test]
	fn a_ledge_stays_and_a_touched_corner_too() {
		let mut t = walk(&[[0.1, 0.0], [2.0, 0.0], [2.0, 0.5], [4.0, 0.5]], |_| false);
		t.finish();
		let c = t.corners(&[[0.0, 2.0], [0.0, 0.0]]);
		is(&c, &[[0.0, 2.0], [0.0, 0.0], [2.0, 0.0], [2.0, 0.5], [4.0, 0.5]], 0.13);
		assert_eq!(c[1], [0.0, 0.0]);
	}

	#[test]
	fn three_walls_are_closed_on_demand() {
		let p = [[0.0, 0.8], [0.0, 3.0], [4.0, 3.0], [4.0, 0.0], [0.7, 0.0]];
		assert!(closed(&p, false).is_none());
		is(&closed(&p, true).unwrap(), &ROOM, 0.01);
	}

	#[test]
	fn nothing_and_little() {
		let mut t = Trace::default();
		t.finish();
		assert!(t.corners(&[]).is_empty() && !t.came_back(&[]) && t.length() == 0.0);
		t.push(0.0, Some([1.0, 1.0]));
		t.finish();
		assert_eq!(t.corners(&[]).len(), 1);
		t.push(1.0, None);
		assert!(!t.is_seen());
	}
}
