//! A robot that draws a room the way a person does, in a made-up room: a step in the
//! wall, a sofa, a table, shelves, four base stations of which some get blocked, bumped or switched off.
//! Shaking hand, the jerk of the trigger, wrong points taken back, any first corner, both directions.
//! The room and everything in it are invented for the test. Tests only; created with Claude (AI).

use glam::{Affine3A, Quat, Vec3, Vec3A};

use crate::room_align::{Drift, Stations, find, stations_moved};
use crate::room_chain::{AddResult, CLOSE_DIST, Chain, History, P, snap_ortho};
use crate::room_frame::view_of;
use crate::room_touch::TouchFilter;

/// corners of the floor, with a step in one wall
const ROOM: [P; 6] = [[0.0, 0.0], [3.6, 0.0], [3.6, 0.5], [5.4, 0.5], [5.4, 3.2], [0.0, 3.2]];
/// things that hide the light of the stations: min and max corner (none stands at the middle of a wall higher than
/// the hand reaches: the robot touches there too, by mistake)
const THINGS: [([f32; 3], [f32; 3]); 4] = [
	([0.05, 0.0, 0.3], [0.4, 2.0, 1.2]),  // shelves
	([2.0, 0.0, 1.1], [2.9, 0.72, 1.7]),  // table
	([4.2, 0.0, 0.55], [5.1, 1.3, 1.0]),  // cabinet
	([1.4, 0.0, 2.3], [3.4, 0.8, 3.15]), // sofa
];
/// door, shelves, cabinet, window
const STATIONS: [[f32; 3]; 4] = [[5.25, 2.2, 3.05], [0.25, 2.1, 0.75], [4.65, 1.45, 0.8], [0.9, 1.6, 0.1]];

struct Rng(u64);
impl Rng {
	fn f(&mut self) -> f32 {
		self.0 ^= self.0 << 13;
		self.0 ^= self.0 >> 7;
		self.0 ^= self.0 << 17;
		(self.0 >> 40) as f32 / (1u64 << 24) as f32
	}
	fn n(&mut self, sigma: f32) -> f32 {
		let s: f32 = (0..12).map(|_| self.f()).sum::<f32>() - 6.0;
		s * sigma
	}
}

fn blocked(from: Vec3A, to: Vec3A) -> bool {
	THINGS.iter().any(|(lo, hi)| {
		let d = to - from;
		let (mut a, mut b) = (0.01f32, 0.99f32);
		for i in 0..3 {
			if d[i].abs() < 1e-6 {
				if from[i] < lo[i] || from[i] > hi[i] {
					return false;
				}
				continue;
			}
			let (t0, t1) = ((lo[i] - from[i]) / d[i], (hi[i] - from[i]) / d[i]);
			a = a.max(t0.min(t1));
			b = b.min(t0.max(t1));
		}
		a < b
	})
}

/// The controller as the program gets it
struct Hand {
	t: f64,
	filter: TouchFilter,
	/// for the 3D picture: [time, real hand, shown hand, which stations see it] of every 4th frame
	trace: Option<Vec<String>>,
	n: usize,
	/// how far the guessed position has run away, and its speed
	ghost: Vec3A,
	speed: Vec3A,
	shown: Vec3A,
}

impl Hand {
	fn frame(&mut self, r: &mut Rng, real: Vec3A, on: &[bool; 4], flicker: f32) {
		let dt = 1.0 / 120.0;
		self.t += dt;
		let seen = r.f() > flicker && (0..4).any(|i| on[i] && !blocked(STATIONS[i].into(), real));
		if seen {
			self.ghost = Vec3A::ZERO;
			self.speed = Vec3A::ZERO;
		} else {
			self.speed += Vec3A::new(r.n(0.04), r.n(0.02), r.n(0.04)) + Vec3A::new(0.012, 0.0, 0.008);
			self.ghost += self.speed * dt as f32;
		}
		self.shown = real + self.ghost + Vec3A::new(r.n(0.002), r.n(0.002), r.n(0.002));
		self.filter.push(self.t, self.shown, seen);
		self.n += 1;
		if self.n % 4 == 0
			&& let Some(t) = &mut self.trace
		{
			let sees = (0..4).filter(|i| on[*i] && !blocked(STATIONS[*i].into(), real)).map(|i| 1 << i).sum::<u32>();
			let (a, b) = (real, self.shown);
			t.push(format!("[{:.2},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{sees},{}]", self.t, a.x, a.y, a.z, b.x, b.y, b.z, u8::from(seen)));
		}
	}
}

struct Outcome {
	/// the largest error of a corner (metres); None = the room was not finished
	worst: Option<f32>,
	asked_again: usize,
}

fn draw(seed: u64, on: [bool; 4], flicker: f32, new_way: bool) -> Outcome {
	draw_traced(seed, on, flicker, new_way, None).0
}

fn draw_traced(seed: u64, on: [bool; 4], flicker: f32, new_way: bool, trace: Option<Vec<String>>) -> (Outcome, String) {
	let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
	let n = ROOM.len();
	let start = (r.f() * n as f32) as usize % n;
	let back = r.f() < 0.5;
	let order: Vec<P> = (0..n).map(|i| ROOM[if back { (start + n - i) % n } else { (start + i) % n }]).collect();
	let mut events: Vec<String> = Vec::new();
	let mut hand = Hand { t: 0.0, filter: TouchFilter::new(), trace, n: 0, ghost: Vec3A::ZERO, speed: Vec3A::ZERO, shown: Vec3A::ZERO };
	let mut chain = Chain::default();
	let mut hist = History::new();
	let mut asked_again = 0;
	// (point, is it a slip that is taken back)
	let mut todo: Vec<(P, bool)> = Vec::new();
	for (i, p) in order.iter().enumerate() {
		if i > 1 && r.f() < 0.15 {
			let q = order[i - 1];
			todo.push(([(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5], true));
		}
		todo.push((*p, false));
	}
	todo.push((order[0], false)); // closes the room
	let mut at = Vec3A::new(2.6, 1.0, 1.9);
	for (goal, slip) in todo {
		let mut ok = false;
		for attempt in 0..8 {
			// the corner is touched at a height that is easy to reach; when the program says that the
			// stations do not see the controller, the hand goes up
			let y = if attempt == 0 { 0.9 + r.f() * 0.6 } else { 1.5 + r.f() * 0.5 };
			let aim = Vec3A::new(goal[0] + r.n(0.008), y, goal[1] + r.n(0.008));
			let from = at;
			for k in 0..90 {
				let s = (k as f32 / 89.0).min(1.0);
				hand.frame(&mut r, from + (aim - from) * (s * s * (3.0 - 2.0 * s)), &on, flicker);
			}
			for _ in 0..40 {
				let shake = Vec3A::new(r.n(0.001), 0.0, r.n(0.001));
				hand.frame(&mut r, aim + shake, &on, flicker);
			}
			// the trigger jerks the hand
			let jerk = Vec3A::new(r.n(0.012), r.n(0.01), r.n(0.012));
			for k in 1..=3 {
				hand.frame(&mut r, aim + jerk * (k as f32 / 3.0), &on, flicker);
			}
			at = aim;
			let p = if new_way {
				match hand.filter.touch(hand.t) {
					Ok(p) => p,
					Err(why) => {
						events.push(event(hand.t, if why == crate::room_touch::Shaky::NotSeen { "lost" } else { "moving" }, &chain));
						asked_again += 1;
						continue;
					}
				}
			} else {
				hand.shown
			};
			let before = chain.state();
			let res = if new_way { chain.add_point([p.x, p.z], true) } else { old_add(&mut chain, [p.x, p.z]) };
			match res {
				AddResult::Added | AddResult::Closed => {
					events.push(event(hand.t, if chain.closed { "closed" } else if slip { "slip" } else { "point" }, &chain));
					hist.commit(before);
					ok = true;
					break;
				}
				AddResult::Rejected(_) => {
					events.push(event(hand.t, "rejected", &chain));
					asked_again += 1;
				}
			}
		}
		if !ok {
			events.push(event(hand.t, "gave up", &chain));
			return (Outcome { worst: None, asked_again }, story(&hand, &events, None));
		}
		if slip {
			for _ in 0..60 {
				hand.frame(&mut r, at, &on, flicker);
			}
			assert!(hist.undo(&mut chain));
			events.push(event(hand.t, "undo", &chain));
		}
	}
	if !chain.closed || chain.verts.len() != n {
		return (Outcome { worst: None, asked_again }, story(&hand, &events, None));
	}
	let worst = chain.verts.iter().zip(&order).map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1])).fold(0.0, f32::max);
	(Outcome { worst: Some(worst), asked_again }, story(&hand, &events, Some(worst)))
}

fn event(t: f64, what: &str, c: &Chain) -> String {
	format!("{{\"t\":{t:.2},\"e\":\"{what}\",\"v\":{:?},\"c\":{}}}", c.verts, c.closed)
}

fn story(h: &Hand, events: &[String], worst: Option<f32>) -> String {
	format!("{{\"frames\":[{}],\"events\":[{}],\"worst\":{}}}", h.trace.as_deref().unwrap_or_default().join(","), events.join(","), worst.map_or("null".to_string(), |w| w.to_string()))
}

/// `ROOM_TRACE=file`: the same robot, written down for the 3D picture
#[test]
fn robot_story_for_the_picture() {
	let Ok(path) = std::env::var("ROOM_TRACE") else { return };
	let all = [true; 4];
	let no_window = [true, true, true, false];
	let run = |on, new, seed| draw_traced(seed, on, 0.0, new, Some(Vec::new()));
	// a run with a slip, a drawing with a station off that has to be asked again, and the old way beside each
	let a = (1..200).find(|s| run(all, true, *s).1.contains("undo") && run(all, false, *s).0.worst.is_some_and(|w| w > 0.25)).unwrap();
	let b = (1..200).find(|s| { let n = run(no_window, true, *s); n.0.worst.is_some() && (1..5).contains(&n.0.asked_again) && run(no_window, false, *s).0.worst.is_some_and(|w| w > 0.5) }).unwrap();
	let list: Vec<String> = [("new_all", all, true, a), ("old_all", all, false, a), ("new_off", no_window, true, b), ("old_off", no_window, false, b)]
		.map(|(n, on, new, s)| format!("\"{n}\":{{\"on\":{on:?},\"run\":{}}}", run(on, new, s).1))
		.to_vec();
	let things: Vec<String> = THINGS.iter().map(|(a, b)| format!("[{a:?},{b:?}]")).collect();
	std::fs::write(path, format!("{{\"room\":{ROOM:?},\"things\":[{}],\"stations\":{STATIONS:?},\"runs\":{{{}}}}}", things.join(","), list.join(","))).unwrap();
}

/// how it was before 2026-12-30: every wall snapped to the one before it, walls under 0.3 m refused
fn old_add(c: &mut Chain, raw: P) -> AddResult {
	let d = |a: P, b: P| (a[0] - b[0]).hypot(a[1] - b[1]);
	let n = c.verts.len();
	if n >= 3 && d(raw, c.verts[0]) < CLOSE_DIST {
		c.closed = true;
		return AddResult::Closed;
	}
	let p = if n == 0 {
		raw
	} else {
		let dir = (n >= 2).then(|| [c.verts[n - 1][0] - c.verts[n - 2][0], c.verts[n - 1][1] - c.verts[n - 2][1]]);
		snap_ortho(dir, c.verts[n - 1], raw)
	};
	if n > 0 && d(p, c.verts[n - 1]) < 0.3 {
		return AddResult::Rejected(crate::room_chain::Reject::TooClose);
	}
	c.verts.push(p);
	AddResult::Added
}

const RUNS: u64 = 400;

fn many(name: &str, on: [bool; 4], flicker: f32, new_way: bool) -> (f32, f32, usize) {
	let all: Vec<Outcome> = (1..=RUNS).map(|s| draw(s, on, flicker, new_way)).collect();
	let mut errs: Vec<f32> = all.iter().filter_map(|o| o.worst).collect();
	errs.sort_by(f32::total_cmp);
	let lost = all.len() - errs.len();
	let (mid, max) = if errs.is_empty() { (f32::NAN, f32::NAN) } else { (errs[errs.len() / 2], errs[errs.len() - 1]) };
	let again: usize = all.iter().map(|o| o.asked_again).sum();
	println!(
		"{} | {name}: usual error {:.1} cm, worst {:.1} cm, not finished {lost} of {RUNS}, asked to touch again {:.1} per room",
		if new_way { "NEW" } else { "OLD" },
		mid * 100.0,
		max * 100.0,
		again as f32 / RUNS as f32
	);
	(mid, max, lost)
}

#[test]
fn robot_draws_the_room() {
	let all = [true; 4];
	for (name, on, flicker) in [
		("all stations", all, 0.0),
		("tracking flickers", all, 0.004),
		("door station off", [false, true, true, true], 0.0),
		("shelves station off", [true, false, true, true], 0.0),
		("cabinet station off", [true, true, false, true], 0.0),
		("window station off", [true, true, true, false], 0.0),
		("only shelves and cabinet", [false, true, true, false], 0.0),
	] {
		many(name, on, flicker, false);
		let (mid, max, _) = many(name, on, flicker, true);
		if mid.is_finite() {
			assert!(mid < 0.03 && max < 0.08, "{name}: {mid} {max}");
		}
	}
	let (_, _, lost) = many("all stations again", all, 0.0, true);
	assert_eq!(lost, 0);
}

#[test]
fn robot_flies_restarts_and_the_room_stays() {
	// the space is dragged in the game and VR is restarted in the middle, a hundred times
	let mut r = Rng(77);
	let home = Affine3A::from_translation(Vec3::new(-0.02, 0.23, -0.05));
	let frame = home;
	let mut worst = 0.0f32;
	for _ in 0..100 {
		let mut offset = home;
		for _ in 0..50 {
			offset = offset * Affine3A::from_rotation_translation(Quat::from_rotation_y(r.n(0.2)), Vec3::new(r.n(0.3), r.f() * 0.2, r.n(0.3)));
		}
		// a crash here: nothing was written, the next start has the home offset again
		for off in [offset, home] {
			for c in ROOM {
				let c = Vec3::new(c[0], 0.0, c[1]);
				let shown = view_of(&off, &frame).transform_point3(c);
				worst = worst.max(off.transform_point3(shown).distance(frame.transform_point3(c)));
			}
		}
	}
	println!("NEW | 100 flights with restarts: the room moved {:.3} cm", worst * 100.0);
	assert!(worst < 0.002);
}

#[test]
fn robot_bumps_stations_and_puts_the_room_back() {
	let mut r = Rng(5);
	let (mut told, mut false_alarm, mut worst, mut unclear) = (0, 0, 0.0f32, 0);
	for run in 0..400 {
		// the driver counts everything from the main station
		let main = run % 4;
		let names = ["door", "shelves", "cabinet", "window"];
		let as_seen = |place: &[Affine3A; 4], r: &mut Rng, noise: f32| -> Stations {
			let inv = place[main].inverse();
			(0..4)
				.map(|i| {
					let p = inv.transform_point3(place[i].translation.into());
					let e = if i == main { Vec3::ZERO } else { Vec3::new(r.n(noise), r.n(noise), r.n(noise)) };
					(names[i].to_string(), (p + e).into())
				})
				.collect()
		};
		let place: [Affine3A; 4] = std::array::from_fn(|i| Affine3A::from_translation(STATIONS[i].into()));
		let then = as_seen(&place, &mut r, 0.01);
		if !matches!(stations_moved(&then, &as_seen(&place, &mut r, 0.01)), Drift::Still) {
			false_alarm += 1;
		}
		let bump = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.06 + r.f() * 0.1), Vec3::new(0.12 + r.f() * 0.2, 0.0, r.n(0.05)));
		let mut moved = place;
		moved[main] = Affine3A::from_translation(place[main].translation.into()) * bump;
		if matches!(stations_moved(&then, &as_seen(&moved, &mut r, 0.01)), Drift::Room(_)) {
			told += 1;
		}
		// the room of the program is off now; the robot touches two corners
		let drift = moved[main].inverse() * place[main];
		let origin = place[main];
		let wrong = origin * drift * origin.inverse(); // real -> what the program measures
		let i = (r.f() * 6.0) as usize % 6;
		let j = (i + 2 + (r.f() * 3.0) as usize) % 6;
		let mut touch = |c: P| {
			let p = wrong.transform_point3(Vec3::new(c[0] + r.n(0.008), 0.0, c[1] + r.n(0.008)));
			[p.x, p.z]
		};
		let touches = [touch(ROOM[i]), touch(ROOM[j])];
		match find(&ROOM, touches) {
			Ok(fix) => {
				for c in ROOM {
					let c = Vec3::new(c[0], 0.0, c[1]);
					worst = worst.max((fix * wrong).transform_point3(c).distance(c));
				}
			}
			Err(_) => unclear += 1,
		}
	}
	println!("NEW | main station bumped: noticed {told} of 400, false alarms {false_alarm}, after two touches the worst corner is {:.1} cm off, asked for other corners {unclear} times", worst * 100.0);
	assert!(told > 380 && false_alarm == 0);
	assert!(worst < 0.12, "{worst}");
}
