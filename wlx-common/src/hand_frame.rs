//! «Рамка руками»: a picture frame made with both hands, the way a photographer looks for a shot.
//!
//! Only the pure part is here: are the hands in the pose, where are the frame's corners, which part of
//! the eye's picture is inside. No headset, no files, so all of it is tested below. The part that talks to
//! the runtime, saves the photo and shows the card is `wayvr/src/overlays/hand_frame.rs`.
//!
//! The pose: both grips held, the hands are two L shapes in opposite corners. The index fingers point at
//! each other and the thumbs point opposite ways (one up, one down).

use std::time::{Duration, Instant};

use glam::{Affine3A, Mat3A, Vec2, Vec3A, vec2};
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumProperty, EnumString, VariantArray};

/// The pose with the grips held for this long opens the frame
pub const HOLD: Duration = Duration::from_millis(400);
/// The frame stays for this long after a grip slipped (squeezing is not steady)
pub const RELEASE: Duration = Duration::from_millis(400);
/// How long "any pose will do" lasts after the button on the watch
pub const EASY_TIME: Duration = Duration::from_secs(20);

/// The corner between the thumb and the index finger is this far behind the point of the laser, metres
const CORNER_BEHIND: f32 = 0.03;
/// Hands closer or farther apart than this do not make a frame, metres
const HANDS_APART: (f32, f32) = (0.06, 1.0);
/// The frame is at least this wide and high, metres
const MIN_SIDE: f32 = 0.04;
/// A laser less steep than this only runs along the watch and does not point at it (cosine to its normal)
const AIMED_AT: f32 = 0.42;
/// The look is this much closer to the watch than to the frame between the hands, radians
const LOOKS_CLOSER: f32 = 0.07;
/// So far away is what she photographs, more or less, metres. It matters only when the picture is from the
/// other eye than the one she aims with: from 1 metre to the horizon the photo is off by less than 2 degrees.
const LIKELY_DISTANCE: f32 = 2.0;
/// The short side is at least this part of the long one
const MIN_RATIO: f32 = 0.35;
/// A frame tilted less than this is made level (and eased into its real tilt up to twice of it), radians
const LEVEL_SNAP: f32 = 0.12;

pub const SCALE_DEFAULT: f32 = 0.75;
pub const SCALE_RANGE: (f32, f32) = (0.3, 1.8);

/// What the right trigger does with the picture in the frame
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
	#[default]
	Photo,
	Translate,
	Code,
}

impl Mode {
	pub const fn next(self) -> Self {
		match self {
			Self::Photo => Self::Translate,
			Self::Translate => Self::Code,
			Self::Code => Self::Photo,
		}
	}
}

/// The eye she looks through the frame with: the frame is near and the world is far, so each eye sees
/// another piece of the world in it
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray,
)]
pub enum AimEye {
	#[strum(props(Text = "Ліве"))]
	Left,
	#[strum(props(Text = "Посередині"))]
	Both,
	#[default]
	#[strum(props(Text = "Праве"))]
	Right,
}

/// How exact the pose of the hands has to be
#[derive(
	Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, AsRefStr, EnumString, EnumProperty, VariantArray,
)]
pub enum PoseCare {
	#[strum(props(Text = "Легко"))]
	Easy,
	#[default]
	#[strum(props(Text = "Звичайно"))]
	Normal,
	#[strum(props(Text = "Точно"))]
	Strict,
}

impl PoseCare {
	/// The cosine every finger has to reach towards its direction
	const fn threshold(self) -> f32 {
		match self {
			Self::Easy => 0.3,
			Self::Normal => 0.45,
			Self::Strict => 0.65,
		}
	}
}

/// In which corner each hand is
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Corners {
	/// left hand below with its thumb up, right hand above with its thumb down
	LeftLow,
	/// left hand above with its thumb down, right hand below with its thumb up
	LeftHigh,
	/// started with the button: only where the hands are matters
	Any,
}

impl Corners {
	/// The mode the frame opens with, the same as in the program she is used to
	pub const fn mode(self) -> Mode {
		match self {
			Self::LeftLow | Self::Any => Mode::Photo,
			Self::LeftHigh => Mode::Translate,
		}
	}
}

/// One hand: the pose points where the laser points (-Z), +Y is where the thumb is
#[derive(Clone, Copy, Debug)]
pub struct Hand {
	pub pose: Affine3A,
	pub tracked: bool,
	pub grip: bool,
}

impl Hand {
	fn index(&self) -> Vec3A {
		-self.pose.matrix3.z_axis.normalize_or_zero()
	}
	fn thumb(&self) -> Vec3A {
		self.pose.matrix3.y_axis.normalize_or_zero()
	}
	fn corner(&self) -> Vec3A {
		self.pose.translation - self.index() * CORNER_BEHIND
	}
	/// Does the laser go through this window, and not only along it?
	fn points_at(&self, window: &Affine3A, half: Vec2) -> bool {
		let normal = window.matrix3.z_axis.normalize_or_zero();
		let steep = self.index().dot(normal);
		if !self.tracked || steep.abs() < AIMED_AT {
			return false;
		}
		let dist = (window.translation - self.pose.translation).dot(normal) / steep;
		if !(dist.is_finite() && dist > 0.0) {
			return false;
		}
		let at = window.inverse().transform_point3a(self.pose.translation + self.index() * dist);
		at.x.abs() <= half.x && at.y.abs() <= half.y
	}
}

/// Where the hands have to be in every case: seen, apart like a frame, in front of the face
fn hands_in_place(hmd: &Affine3A, hands: &[Hand; 2]) -> bool {
	if !hands.iter().all(|h| h.tracked && h.pose.is_finite()) || !hmd.is_finite() {
		return false;
	}
	let (l, r) = (hands[0].corner(), hands[1].corner());
	if !(HANDS_APART.0..=HANDS_APART.1).contains(&l.distance(r)) {
		return false;
	}
	// in front: the middle is within about 60 degrees of the look
	let to_middle = ((l + r) * 0.5 - hmd.translation).normalize_or_zero();
	let look = -hmd.matrix3.z_axis.normalize_or_zero();
	// not crossed: the left hand is on the left
	let right = hmd.matrix3.x_axis.normalize_or_zero();
	to_middle.dot(look) > 0.5 && (r - l).dot(right) > 0.0
}

/// Do the hands make a frame right now (the grips do not matter here)?
pub fn pose(hmd: &Affine3A, hands: &[Hand; 2], care: PoseCare) -> Option<Corners> {
	if !hands_in_place(hmd, hands) {
		return None;
	}
	let right = hmd.matrix3.x_axis.normalize_or_zero();
	let up = hmd.matrix3.y_axis.normalize_or_zero();
	let least = care.threshold();
	let [l, r] = hands;
	if l.index().dot(right) < least || r.index().dot(-right) < least {
		return None;
	}
	let (lt, rt) = (l.thumb().dot(up), r.thumb().dot(up));
	if lt >= least && rt <= -least {
		Some(Corners::LeftLow)
	} else if lt <= -least && rt >= least {
		Some(Corners::LeftHigh)
	} else {
		None
	}
}

/// Is she busy with the watch: looks at it (and not between the hands) or points at it?
///
/// A raised wrist with the watch and the other hand that reaches for it are nearly the same pose as a frame.
/// `watch`: the longer side of the watch is 1 there, `half`: half of its sides in the same units.
pub fn uses_watch(hmd: &Affine3A, hands: &[Hand; 2], watch: &Affine3A, half: Vec2) -> bool {
	let look = -hmd.matrix3.z_axis.normalize_or_zero();
	let away = |p: Vec3A| {
		let cos = (p - hmd.translation).normalize_or_zero().dot(look);
		cos.clamp(-1.0, 1.0).acos()
	};
	let middle = (hands[0].corner() + hands[1].corner()) * 0.5;
	away(watch.translation) + LOOKS_CLOSER < away(middle) || hands.iter().any(|h| h.points_at(watch, half))
}

/// What the hands are doing
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase {
	/// nothing to do with a frame
	Idle,
	/// the pose is there, but the grips are not held (yet): the lasers still work, only the grips do not
	/// take windows any more (one of them is always squeezed first)
	Posed(Corners),
	/// the grips are held too: `0..1` of the time that opens the frame
	Forming(Corners, f32),
	/// the frame is open
	Open(Corners),
	/// a shot was made: waiting until the grips are let go
	Done,
}

impl Phase {
	/// The hands belong to the frame: they point past everything and press nothing
	pub const fn owns_hands(self) -> bool {
		!matches!(self, Self::Idle | Self::Posed(_))
	}
}

/// Follows the hands from frame to frame
#[derive(Default)]
pub struct Detector {
	open: Option<Corners>,
	forming: Option<(Corners, Instant)>,
	/// a grip slipped (or the shot is made and the grips are let go) since then
	loose: Option<Instant>,
	done: bool,
	easy_until: Option<Instant>,
}

impl Detector {
	/// The button on the watch: for a while both grips are enough, in any pose. Pressed again: no more.
	/// Tells whether it is on now.
	pub fn toggle_easy(&mut self, now: Instant) -> bool {
		self.easy_until = (!self.is_easy(now)).then(|| now + EASY_TIME);
		self.easy_until.is_some()
	}

	pub fn is_easy(&self, now: Instant) -> bool {
		self.easy_until.is_some_and(|t| now < t)
	}

	/// The shot is made (or the frame is not wanted any more): the frame closes
	pub fn finish(&mut self) {
		*self = Self {
			done: true,
			..Self::default()
		};
	}

	pub fn reset(&mut self) {
		*self = Self::default();
	}

	/// `free`: no hand holds or presses a window
	pub fn update(
		&mut self,
		now: Instant,
		hmd: &Affine3A,
		hands: &[Hand; 2],
		care: PoseCare,
		free: bool,
	) -> Phase {
		let grips = hands.iter().all(|h| h.tracked && h.grip);

		if self.done {
			if hands.iter().any(|h| h.grip) {
				self.loose = None;
				return Phase::Done;
			}
			if now - *self.loose.get_or_insert(now) < RELEASE / 4 {
				return Phase::Done;
			}
			self.done = false;
			self.loose = None;
			return Phase::Idle;
		}

		// open: the grips keep it, the pose does not matter, so the wrists are free to choose the picture
		if let Some(corners) = self.open {
			if grips {
				self.loose = None;
				return Phase::Open(corners);
			}
			if now - *self.loose.get_or_insert(now) < RELEASE {
				return Phase::Open(corners);
			}
			self.reset();
			return Phase::Idle;
		}

		if self.easy_until.is_some() && !self.is_easy(now) {
			self.easy_until = None;
		}
		let corners = if !free {
			None
		} else if let Some(c) = pose(hmd, hands, care) {
			Some(c)
		} else if self.is_easy(now) && grips && hands_in_place(hmd, hands) {
			Some(Corners::Any)
		} else {
			None
		};
		let Some(corners) = corners else {
			self.forming = None;
			return Phase::Idle;
		};
		if !grips {
			self.forming = None;
			return Phase::Posed(corners);
		}
		let since = match self.forming {
			Some((c, t)) if c == corners => t,
			_ => {
				self.forming = Some((corners, now));
				now
			}
		};
		let held = now - since;
		if held >= HOLD {
			self.forming = None;
			self.easy_until = None;
			self.open = Some(corners);
			return Phase::Open(corners);
		}
		Phase::Forming(corners, held.as_secs_f32() / HOLD.as_secs_f32())
	}
}

/// The frame in the world. It always faces the eye she aims with, so the photo is not skewed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
	pub center: Vec3A,
	/// unit axes as she sees them; `right` x `up` points at her
	pub right: Vec3A,
	pub up: Vec3A,
	/// metres
	pub size: Vec2,
}

impl Frame {
	/// Between the hands, seen from `aim`: with `scale` 1 two opposite corners are exactly where the eye
	/// sees the hands, however far each of them is
	pub fn between(hmd: &Affine3A, aim: Vec3A, hands: &[Hand; 2], corners: Corners, scale: f32) -> Option<Self> {
		let [l, r] = [hands[0].corner() - aim, hands[1].corner() - aim];
		let [l_dir, r_dir] = [l.normalize_or_zero(), r.normalize_or_zero()];
		let ahead = (l_dir + r_dir).normalize_or_zero();
		let depth = (l.dot(ahead) + r.dot(ahead)) * 0.5;
		if !depth.is_finite() || depth < 0.05 || l_dir.dot(ahead) < 0.1 || r_dir.dot(ahead) < 0.1 {
			return None;
		}
		let to_eye = -ahead;
		let on_plane = |dir: Vec3A| dir * (depth / dir.dot(ahead));
		let diagonal = on_plane(r_dir) - on_plane(l_dir);

		// how the hands lean: the fingers give the sides of the frame
		let (hand_right, hand_up) = match corners {
			Corners::LeftLow => (hands[0].index() - hands[1].index(), hands[0].thumb() - hands[1].thumb()),
			Corners::LeftHigh => (hands[0].index() - hands[1].index(), hands[1].thumb() - hands[0].thumb()),
			Corners::Any => (hmd.matrix3.x_axis, hmd.matrix3.y_axis),
		};
		let from_right = hand_right.reject_from_normalized(to_eye).normalize_or_zero();
		let from_up = hand_up.cross(to_eye).normalize_or_zero();
		let mut right = (from_right + from_up).normalize_or_zero();
		// the fingers say nothing useful (they point at the eye): the head knows better
		if right.length_squared() < 0.5 || right.dot(hmd.matrix3.x_axis) <= 0.0 {
			right = hmd.matrix3.x_axis.reject_from_normalized(to_eye).normalize_or_zero();
			if right.length_squared() < 0.5 {
				return None;
			}
		}
		let right = level(right, to_eye);
		let up = to_eye.cross(right);

		let mut size = vec2(diagonal.dot(right).abs(), diagonal.dot(up).abs()) * scale;
		size.x = size.x.max(size.y * MIN_RATIO).max(MIN_SIDE);
		size.y = size.y.max(size.x * MIN_RATIO).max(MIN_SIDE);
		size.is_finite().then_some(Self {
			center: aim + ahead * depth,
			right,
			up,
			size,
		})
	}

	/// Top left, top right, bottom right, bottom left, as she sees them
	pub fn corners(&self) -> [Vec3A; 4] {
		let (x, y) = (self.right * (self.size.x * 0.5), self.up * (self.size.y * 0.5));
		[
			self.center - x + y,
			self.center + x + y,
			self.center + x - y,
			self.center - x - y,
		]
	}

	/// A window here, `width` metres wide, moved `down` metres
	pub fn window(&self, width: f32, down: f32) -> Affine3A {
		Affine3A {
			matrix3: Mat3A::from_cols(
				self.right * width,
				self.up * width,
				self.right.cross(self.up) * width,
			),
			translation: self.center - self.up * down,
		}
	}
}

/// A nearly level frame becomes level: photos with a straight horizon look better
fn level(right: Vec3A, to_eye: Vec3A) -> Vec3A {
	let flat = Vec3A::Y.cross(to_eye);
	// looking (nearly) straight up or down there is no horizon
	if flat.length() < 0.35 {
		return right;
	}
	let flat = flat.normalize();
	let flat = if flat.dot(right) < 0.0 { -flat } else { flat };
	let up = to_eye.cross(flat);
	let tilt = right.dot(up).atan2(right.dot(flat));
	let eased = ((tilt.abs() - LEVEL_SNAP) * 2.0).clamp(0.0, tilt.abs()) * tilt.signum();
	flat * eased.cos() + up * eased.sin()
}

/// How far an eye sees to each side: tangents, right and up are positive
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fov {
	pub left: f32,
	pub right: f32,
	pub up: f32,
	pub down: f32,
}

/// One eye of the headset, the way the runtime reported it for this frame
#[derive(Clone, Copy, Debug)]
pub struct Eye {
	pub pose: Affine3A,
	pub fov: Fov,
}

impl Eye {
	/// Where the direction is in this eye's picture: `0..1` from the top left. `None`: behind the eye.
	pub fn project(&self, dir: Vec3A) -> Option<Vec2> {
		let d = self.pose.matrix3.transpose() * dir;
		let depth = -d.z;
		if !d.is_finite() || depth <= d.length() * 0.05 {
			return None;
		}
		let Fov { left, right, up, down } = self.fov;
		let (w, h) = (right - left, up - down);
		if w <= 0.01 || h <= 0.01 {
			return None;
		}
		Some(vec2((d.x / depth - left) / w, (up - d.y / depth) / h))
	}
}

/// The place she aims from
pub fn aim_point(eyes: &[Eye; 2], aim: AimEye) -> Vec3A {
	match aim {
		AimEye::Left => eyes[0].pose.translation,
		AimEye::Right => eyes[1].pose.translation,
		AimEye::Both => (eyes[0].pose.translation + eyes[1].pose.translation) * 0.5,
	}
}

/// The corners of the frame, as seen from `aim`, in the picture of `eye`
pub fn quad(frame: &Frame, aim: Vec3A, eye: &Eye) -> Option<[Vec2; 4]> {
	let [a, b, c, d] = frame.corners().map(|p| {
		let there = aim + (p - aim).normalize_or_zero() * LIKELY_DISTANCE;
		eye.project(there - eye.pose.translation)
	});
	Some([a?, b?, c?, d?])
}

/// A picture in memory: rows from the top, 3 bytes a pixel
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Rgb {
	pub width: u32,
	pub height: u32,
	pub data: Vec<u8>,
}

impl Rgb {
	pub fn new(width: u32, height: u32, data: Vec<u8>) -> Option<Self> {
		(width > 0 && height > 0 && data.len() == width as usize * height as usize * 3).then_some(Self {
			width,
			height,
			data,
		})
	}

	/// Between the pixels: `x`, `y` in pixels, the middle of the first pixel is 0.5
	fn sample(&self, x: f32, y: f32) -> [u8; 3] {
		let x = (x - 0.5).clamp(0.0, (self.width - 1) as f32);
		let y = (y - 0.5).clamp(0.0, (self.height - 1) as f32);
		let (x0, y0) = (x as usize, y as usize);
		let x1 = (x0 + 1).min(self.width as usize - 1);
		let y1 = (y0 + 1).min(self.height as usize - 1);
		let (fx, fy) = (x - x0 as f32, y - y0 as f32);
		let at = |x: usize, y: usize, c: usize| f32::from(self.data[(y * self.width as usize + x) * 3 + c]);
		std::array::from_fn(|c| {
			let top = at(x0, y0, c) * (1.0 - fx) + at(x1, y0, c) * fx;
			let bottom = at(x0, y1, c) * (1.0 - fx) + at(x1, y1, c) * fx;
			(top * (1.0 - fy) + bottom * fy + 0.5) as u8
		})
	}

	/// Smaller copy, no side longer than `side` (each pixel is the average of what it covers)
	pub fn shrunk(&self, side: u32) -> Self {
		let long = self.width.max(self.height);
		if long <= side || side == 0 {
			return self.clone();
		}
		let scale = f64::from(long) / f64::from(side);
		let width = ((f64::from(self.width) / scale).round() as u32).max(1);
		let height = ((f64::from(self.height) / scale).round() as u32).max(1);
		let span = |i: u32, n: u32, of: u32| {
			let a = (u64::from(i) * u64::from(of) / u64::from(n)) as usize;
			let b = (u64::from(i + 1) * u64::from(of) / u64::from(n)) as usize;
			a..b.max(a + 1)
		};
		let mut data = Vec::with_capacity(width as usize * height as usize * 3);
		for y in 0..height {
			let rows = span(y, height, self.height);
			for x in 0..width {
				let cols = span(x, width, self.width);
				let mut sum = [0u32; 3];
				for sy in rows.clone() {
					let row = sy * self.width as usize;
					for sx in cols.clone() {
						let p = (row + sx) * 3;
						for (c, s) in sum.iter_mut().enumerate() {
							*s += u32::from(self.data[p + c]);
						}
					}
				}
				let n = (rows.len() * cols.len()) as u32;
				data.extend(sum.map(|s| ((s + n / 2) / n) as u8));
			}
		}
		Self { width, height, data }
	}

	/// Brightness only, for the search of a QR code
	pub fn gray(&self) -> Vec<u8> {
		self
			.data
			.chunks_exact(3)
			.map(|p| ((u32::from(p[0]) * 77 + u32::from(p[1]) * 151 + u32::from(p[2]) * 28) >> 8) as u8)
			.collect()
	}
}

/// Maps the unit square (0,0 = top left) onto the four corners
struct Homography([f32; 8]);

impl Homography {
	fn new(q: &[Vec2; 4]) -> Option<Self> {
		// Heckbert: corners at (0,0) (1,0) (1,1) (0,1)
		let [p0, p1, p2, p3] = *q;
		let s = p0 - p1 + p2 - p3;
		let (d1, d2) = (p1 - p2, p3 - p2);
		let det = d1.x * d2.y - d2.x * d1.y;
		if !det.is_finite() || det.abs() < 1e-9 {
			return None;
		}
		let g = (s.x * d2.y - d2.x * s.y) / det;
		let h = (d1.x * s.y - s.x * d1.y) / det;
		Some(Self([
			p1.x - p0.x + g * p1.x,
			p3.x - p0.x + h * p3.x,
			p0.x,
			p1.y - p0.y + g * p1.y,
			p3.y - p0.y + h * p3.y,
			p0.y,
			g,
			h,
		]))
	}

	fn map(&self, u: f32, v: f32) -> Vec2 {
		let [a, b, c, d, e, f, g, h] = self.0;
		let w = g * u + h * v + 1.0;
		vec2(a * u + b * v + c, d * u + e * v + f) / w
	}
}

/// The part of the frame that is inside the picture: `u0, v0, u1, v1` (the eye does not see past its edge)
fn visible_part(h: &Homography) -> Option<[f32; 4]> {
	const STEP: f32 = 0.01;
	const DOTS: usize = 17;
	let inside = |u: f32, v: f32| {
		let p = h.map(u, v);
		p.is_finite() && (-0.001..=1.001).contains(&p.x) && (-0.001..=1.001).contains(&p.y)
	};
	let mut part = [0.0, 0.0, 1.0, 1.0];
	// each round moves in the side with the most dots outside
	for _ in 0..400 {
		let [u0, v0, u1, v1] = part;
		if u1 - u0 < 0.15 || v1 - v0 < 0.15 {
			return None;
		}
		let along = |a: f32, b: f32, i: usize| a + (b - a) * i as f32 / (DOTS - 1) as f32;
		let mut outside = [0usize; 4];
		for i in 0..DOTS {
			let (u, v) = (along(u0, u1, i), along(v0, v1, i));
			for (n, ok) in outside
				.iter_mut()
				.zip([inside(u0, v), inside(u, v0), inside(u1, v), inside(u, v1)])
			{
				*n += usize::from(!ok);
			}
		}
		let (side, most) = outside.iter().enumerate().max_by_key(|(_, n)| **n)?;
		if *most == 0 {
			return Some(part);
		}
		part[side] += if side < 2 { STEP } else { -STEP };
	}
	None
}

/// The picture inside the frame, straightened. `corners` as [`quad`] gives them, `aspect` = width / height
/// of the frame itself. `None`: (almost) nothing of the frame is in the picture.
pub fn crop(src: &Rgb, corners: &[Vec2; 4], aspect: f32) -> Option<Rgb> {
	if !(aspect.is_finite() && aspect > 0.0) || !corners.iter().all(|c| c.is_finite()) {
		return None;
	}
	let map = Homography::new(corners)?;
	let [u0, v0, u1, v1] = visible_part(&map)?;
	let of_src = vec2(src.width as f32, src.height as f32);

	// as many pixels as the picture has there, in the proportions of the frame
	let at = |u: f32, v: f32| map.map(u, v) * of_src;
	let (tl, tr, br, bl) = (at(u0, v0), at(u1, v0), at(u1, v1), at(u0, v1));
	let wide = tl.distance(tr).max(bl.distance(br));
	let high = tl.distance(bl).max(tr.distance(br));
	let aspect = aspect * (u1 - u0) / (v1 - v0);
	let width = wide.max(high * aspect).clamp(1.0, 4096.0);
	let height = (width / aspect).clamp(1.0, 4096.0);
	let (w, h) = (width.round() as u32, height.round() as u32);
	if w < 8 || h < 8 {
		return None;
	}

	let mut data = Vec::with_capacity(w as usize * h as usize * 3);
	for y in 0..h {
		let v = v0 + (v1 - v0) * (y as f32 + 0.5) / h as f32;
		for x in 0..w {
			let u = u0 + (u1 - u0) * (x as f32 + 0.5) / w as f32;
			let p = map.map(u, v) * of_src;
			data.extend(src.sample(p.x, p.y));
		}
	}
	Rgb::new(w, h, data)
}

#[cfg(test)]
mod tests {
	use super::*;
	use glam::{Quat, Vec3, vec3};

	/// A head 1.6 m high that looks forward (-Z)
	fn head() -> Affine3A {
		Affine3A::from_translation(vec3(0.0, 1.6, 0.0))
	}

	/// A hand at `at` whose index finger points to `index` and whose thumb points to `thumb`
	fn hand(at: Vec3, index: Vec3, thumb: Vec3) -> Hand {
		let z = -index.normalize();
		let y = thumb.reject_from(z).normalize();
		Hand {
			pose: Affine3A::from_mat3_translation(glam::Mat3::from_cols(y.cross(z), y, z), at),
			tracked: true,
			grip: true,
		}
	}

	fn frame_hands() -> [Hand; 2] {
		[
			hand(vec3(-0.15, 1.48, -0.45), Vec3::X, Vec3::Y),
			hand(vec3(0.15, 1.72, -0.45), Vec3::NEG_X, Vec3::NEG_Y),
		]
	}

	fn mirrored_hands() -> [Hand; 2] {
		[
			hand(vec3(-0.15, 1.72, -0.45), Vec3::X, Vec3::NEG_Y),
			hand(vec3(0.15, 1.48, -0.45), Vec3::NEG_X, Vec3::Y),
		]
	}

	const WATCH_HALF: Vec2 = vec2(0.3, 0.5);

	/// The watch on the left wrist, where it is when nothing was changed
	fn watch_on(left: &Hand) -> Affine3A {
		use crate::watch_place::{WATCH_POS, WATCH_ROT, WATCH_SCALE};
		left.pose * Affine3A::from_scale_rotation_translation(Vec3::splat(WATCH_SCALE), WATCH_ROT, WATCH_POS)
	}

	#[test]
	fn the_watch_stays_usable() {
		// the left wrist is raised so that the watch faces the eyes, the right hand points at it from below
		let left = hand(vec3(0.12, 1.5, -0.33), Vec3::X, Vec3::NEG_Y);
		let watch = watch_on(&left);
		let from = vec3(0.22, 1.25, -0.1);
		for target in [vec3(0.0, 0.0, 0.0), vec3(-0.2, -0.4, 0.0), vec3(0.2, 0.4, 0.0)] {
			let target = Vec3::from(watch.transform_point3a(target.into()));
			let right = hand(from, target - from, Vec3::Y);
			let hands = [left, right];
			assert!(right.points_at(&watch, WATCH_HALF));
			// this is why the watch has to be asked at all
			assert_eq!(pose(&head(), &hands, PoseCare::Easy), Some(Corners::LeftHigh));
			assert!(uses_watch(&head(), &hands, &watch, WATCH_HALF));
		}
		// only a look at the clock with both hands busy in the game: the look says it
		let right = hand(vec3(0.3, 1.3, -0.35), Vec3::NEG_X, Vec3::Y);
		assert!(!right.points_at(&watch, WATCH_HALF));
		assert!(uses_watch(&head(), &[left, right], &watch, WATCH_HALF));
	}

	#[test]
	fn the_watch_does_not_spoil_a_frame() {
		// (she looks between the hands; the wrists are never quite straight)
		for bend in [-0.5_f32, -0.25, 0.0, 0.25, 0.5] {
			for lift in [-0.15_f32, 0.0, 0.15] {
				let [left, _] = mirrored_hands();
				let right = hand(vec3(0.15, 1.48, -0.45), vec3(-1.0, lift, bend), Vec3::Y);
				let hands = [left, right];
				assert_eq!(pose(&head(), &hands, PoseCare::Normal), Some(Corners::LeftHigh));
				assert!(!uses_watch(&head(), &hands, &watch_on(&left), WATCH_HALF), "bend {bend}, lift {lift}");
			}
		}
	}

	fn turned(hands: [Hand; 2], q: Quat, about: Vec3) -> [Hand; 2] {
		let t = Affine3A::from_translation(about) * Affine3A::from_quat(q) * Affine3A::from_translation(-about);
		hands.map(|h| Hand { pose: t * h.pose, ..h })
	}

	#[test]
	fn both_ways_to_make_a_frame() {
		for care in PoseCare::VARIANTS {
			assert_eq!(pose(&head(), &frame_hands(), *care), Some(Corners::LeftLow));
			assert_eq!(pose(&head(), &mirrored_hands(), *care), Some(Corners::LeftHigh));
		}
		assert_eq!(Corners::LeftLow.mode(), Mode::Photo);
		assert_eq!(Corners::LeftHigh.mode(), Mode::Translate);
	}

	#[test]
	fn a_tired_pose_still_counts() {
		// 30 degrees off in each direction, one after another
		for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
			for angle in [-30f32, 30.0] {
				let q = Quat::from_axis_angle(axis, angle.to_radians());
				let hands = turned(frame_hands(), q, vec3(0.0, 1.6, -0.45));
				assert_eq!(
					pose(&head(), &hands, PoseCare::Normal),
					Some(Corners::LeftLow),
					"{axis} {angle}"
				);
			}
		}
	}

	#[test]
	fn everyday_hands_are_no_frame() {
		let (l, r) = (vec3(-0.15, 1.5, -0.45), vec3(0.15, 1.5, -0.45));
		let cases = [
			// lasers forward
			[hand(l, Vec3::NEG_Z, Vec3::Y), hand(r, Vec3::NEG_Z, Vec3::Y)],
			// the right hand presses a button on the watch: both thumbs up
			[hand(l, Vec3::X, Vec3::Y), hand(r, Vec3::NEG_X, Vec3::Y)],
			// typing: palms down
			[hand(l, vec3(0.3, -0.3, -1.0), Vec3::X), hand(r, vec3(-0.3, -0.3, -1.0), Vec3::NEG_X)],
			// arms hanging down
			[
				hand(vec3(-0.25, 0.8, 0.0), Vec3::NEG_Y, Vec3::NEG_Z),
				hand(vec3(0.25, 0.8, 0.0), Vec3::NEG_Y, Vec3::NEG_Z),
			],
			// crossed arms
			[
				hand(r, Vec3::X, Vec3::Y),
				hand(l, Vec3::NEG_X, Vec3::NEG_Y),
			],
			// a proper pose, but behind the back
			turned(frame_hands(), Quat::from_rotation_y(std::f32::consts::PI), vec3(0.0, 1.6, 0.0)),
		];
		for (i, hands) in cases.iter().enumerate() {
			assert_eq!(pose(&head(), hands, PoseCare::Easy), None, "case {i}");
		}
		let mut lost = frame_hands();
		lost[1].tracked = false;
		assert_eq!(pose(&head(), &lost, PoseCare::Easy), None);
	}

	#[test]
	fn works_wherever_she_looks() {
		// the head and the hands turned together: down at the floor, up, to the side
		for q in [
			Quat::from_rotation_x(-1.3),
			Quat::from_rotation_x(1.0),
			Quat::from_rotation_y(2.5),
			Quat::from_rotation_z(0.6),
		] {
			let t = Affine3A::from_quat(q);
			let hands = frame_hands().map(|h| Hand { pose: t * h.pose, ..h });
			assert_eq!(pose(&(t * head()), &hands, PoseCare::Strict), Some(Corners::LeftLow));
		}
	}

	fn grips(mut hands: [Hand; 2], on: bool) -> [Hand; 2] {
		hands.iter_mut().for_each(|h| h.grip = on);
		hands
	}

	#[test]
	fn opens_after_a_while_and_survives_a_slip() {
		let t0 = Instant::now();
		let at = |ms: u64| t0 + Duration::from_millis(ms);
		let mut d = Detector::default();
		let care = PoseCare::Normal;
		let h = head();
		let on = frame_hands();
		let off = grips(on, false);

		assert_eq!(d.update(at(0), &h, &off, care, true), Phase::Posed(Corners::LeftLow));
		assert!(matches!(d.update(at(100), &h, &on, care, true), Phase::Forming(_, p) if p == 0.0));
		assert!(matches!(d.update(at(300), &h, &on, care, true), Phase::Forming(_, p) if (0.4..0.6).contains(&p)));
		// let go too early: starts over
		assert!(matches!(d.update(at(400), &h, &off, care, true), Phase::Posed(_)));
		assert!(matches!(d.update(at(450), &h, &on, care, true), Phase::Forming(_, p) if p == 0.0));
		assert_eq!(d.update(at(900), &h, &on, care, true), Phase::Open(Corners::LeftLow));

		// open: any pose, and a short slip of a grip does not close it
		let forward = [
			hand(vec3(-0.2, 1.5, -0.4), Vec3::NEG_Z, Vec3::Y),
			hand(vec3(0.2, 1.6, -0.4), Vec3::NEG_Z, Vec3::Y),
		];
		assert_eq!(d.update(at(1000), &h, &forward, care, true), Phase::Open(Corners::LeftLow));
		assert_eq!(d.update(at(1100), &h, &off, care, true), Phase::Open(Corners::LeftLow));
		assert_eq!(d.update(at(1300), &h, &on, care, true), Phase::Open(Corners::LeftLow));
		assert_eq!(d.update(at(1600), &h, &off, care, true), Phase::Open(Corners::LeftLow));
		assert_eq!(d.update(at(2100), &h, &off, care, true), Phase::Idle);
	}

	#[test]
	fn after_a_shot_the_grips_must_be_let_go() {
		let t0 = Instant::now();
		let at = |ms: u64| t0 + Duration::from_millis(ms);
		let mut d = Detector::default();
		let (h, on, care) = (head(), frame_hands(), PoseCare::Normal);
		d.update(at(0), &h, &on, care, true);
		assert!(matches!(d.update(at(500), &h, &on, care, true), Phase::Open(_)));
		d.finish();
		assert_eq!(d.update(at(600), &h, &on, care, true), Phase::Done);
		assert_eq!(d.update(at(5000), &h, &on, care, true), Phase::Done);
		let off = grips(on, false);
		assert_eq!(d.update(at(5010), &h, &off, care, true), Phase::Done);
		assert_eq!(d.update(at(5200), &h, &off, care, true), Phase::Idle);
		assert!(matches!(d.update(at(5300), &h, &on, care, true), Phase::Forming(..)));
	}

	#[test]
	fn a_busy_hand_makes_no_frame() {
		let t0 = Instant::now();
		let mut d = Detector::default();
		for ms in [0, 500, 1000] {
			let now = t0 + Duration::from_millis(ms);
			assert_eq!(d.update(now, &head(), &frame_hands(), PoseCare::Easy, false), Phase::Idle);
		}
	}

	#[test]
	fn the_button_needs_only_the_grips() {
		let t0 = Instant::now();
		let at = |ms: u64| t0 + Duration::from_millis(ms);
		let hands = [
			hand(vec3(-0.2, 1.5, -0.4), Vec3::NEG_Z, Vec3::Y),
			hand(vec3(0.2, 1.7, -0.4), Vec3::NEG_Z, Vec3::Y),
		];
		let (h, care) = (head(), PoseCare::Normal);
		let mut d = Detector::default();
		assert_eq!(d.update(at(0), &h, &hands, care, true), Phase::Idle);
		d.toggle_easy(at(0));
		// without the grips the lasers keep working
		assert_eq!(d.update(at(10), &h, &grips(hands, false), care, true), Phase::Idle);
		assert!(matches!(d.update(at(20), &h, &hands, care, true), Phase::Forming(Corners::Any, _)));
		assert_eq!(d.update(at(500), &h, &hands, care, true), Phase::Open(Corners::Any));
		// once used up it is over
		d.finish();
		d.update(at(600), &h, &grips(hands, false), care, true);
		d.update(at(800), &h, &grips(hands, false), care, true);
		assert_eq!(d.update(at(900), &h, &hands, care, true), Phase::Idle);
		// and it does not wait for ever
		d.toggle_easy(at(1000));
		assert_eq!(d.update(at(1000) + EASY_TIME, &h, &hands, care, true), Phase::Idle);
	}

	#[test]
	fn the_frame_is_between_the_hands_and_level() {
		let (h, hands) = (head(), frame_hands());
		let aim = h.translation;
		let f = Frame::between(&h, aim, &hands, Corners::LeftLow, 1.0).unwrap();
		assert!(f.center.distance(Vec3A::new(0.0, 1.6, -0.45)) < 1e-3);
		assert!(f.right.dot(Vec3A::X) > 0.999 && f.up.dot(Vec3A::Y) > 0.999, "{f:?}");
		// the corners of the hands are 3 cm behind the laser's start: 0.30 + 2 * 0.03
		assert!((f.size - vec2(0.36, 0.24)).length() < 0.01, "{:?}", f.size);
		let half = Frame::between(&h, aim, &hands, Corners::LeftLow, 0.5).unwrap();
		assert!((half.size * 2.0 - f.size).length() < 1e-4);

		let [tl, tr, br, bl] = f.corners();
		assert!(tl.x < tr.x && bl.x < br.x && tl.y > bl.y && tr.y > br.y);
		// a window in its place faces her
		let w = f.window(0.4, 0.1);
		assert!(w.matrix3.z_axis.dot(aim - f.center) > 0.0);
		assert!((w.matrix3.x_axis.length() - 0.4).abs() < 1e-4);
		assert!((w.translation.y - 1.5).abs() < 1e-3);
		assert!(w.matrix3.determinant() > 0.0);

		let other = Frame::between(&h, aim, &mirrored_hands(), Corners::LeftHigh, 1.0).unwrap();
		assert!((other.size - f.size).length() < 1e-3 && other.up.dot(f.up) > 0.999);
	}

	#[test]
	fn a_little_tilt_is_levelled_a_real_one_is_kept() {
		let h = head();
		let tilt = |deg: f32| {
			let hands = turned(
				frame_hands(),
				Quat::from_rotation_z(deg.to_radians()),
				vec3(0.0, 1.6, -0.45),
			);
			let f = Frame::between(&h, h.translation, &hands, Corners::LeftLow, 1.0).unwrap();
			f.right.y.atan2(f.right.x).to_degrees()
		};
		assert!(tilt(4.0).abs() < 0.01, "{}", tilt(4.0));
		assert!(tilt(-6.0).abs() < 0.01);
		assert!((tilt(25.0) - 25.0).abs() < 0.5, "{}", tilt(25.0));
		assert!((tilt(-25.0) + 25.0).abs() < 0.5);
		// no jump on the way
		let mut last = tilt(0.0);
		for d in 1..40 {
			let t = tilt(d as f32);
			assert!(t >= last - 0.01 && t - last < 2.5, "{d}: {last} -> {t}");
			last = t;
		}
	}

	#[test]
	fn flat_hands_still_give_a_usable_frame() {
		let hands = [
			hand(vec3(-0.2, 1.6, -0.4), Vec3::NEG_Z, Vec3::Y),
			hand(vec3(0.2, 1.6, -0.4), Vec3::NEG_Z, Vec3::Y),
		];
		let h = head();
		let f = Frame::between(&h, h.translation, &hands, Corners::Any, 1.0).unwrap();
		assert!((f.size.y / f.size.x - MIN_RATIO).abs() < 1e-3, "{:?}", f.size);
	}

	#[test]
	fn hands_at_different_depths_stay_in_the_corners() {
		let h = head();
		let hands = [
			hand(vec3(-0.12, 1.5, -0.35), Vec3::X, Vec3::Y),
			hand(vec3(0.2, 1.75, -0.55), Vec3::NEG_X, Vec3::NEG_Y),
		];
		let f = Frame::between(&h, h.translation, &hands, Corners::LeftLow, 1.0).unwrap();
		let eye = Eye { pose: h, fov: WIDE };
		let [_, tr, _, bl] = quad(&f, h.translation, &eye).unwrap();
		let seen = |i: usize| eye.project(hands[i].corner() - h.translation).unwrap();
		assert!(bl.distance(seen(0)) < 1e-3 && tr.distance(seen(1)) < 1e-3, "{bl} {} {tr} {}", seen(0), seen(1));
	}

	const WIDE: Fov = Fov {
		left: -1.0,
		right: 1.0,
		up: 1.0,
		down: -1.0,
	};

	#[test]
	fn projection_knows_up_from_down() {
		let eye = Eye {
			pose: head(),
			fov: Fov { left: -1.2, right: 0.8, up: 0.9, down: -1.1 },
		};
		let p = |x, y, z| eye.project(Vec3A::new(x, y, z));
		assert!(p(-1.2, 0.9, -1.0).unwrap().distance(vec2(0.0, 0.0)) < 1e-5);
		assert!(p(0.8, -1.1, -1.0).unwrap().distance(vec2(1.0, 1.0)) < 1e-5);
		assert!(p(0.0, 0.0, -5.0).unwrap().distance(vec2(0.6, 0.45)) < 1e-5);
		assert_eq!(p(0.0, 0.0, 1.0), None);
		// a turned eye
		let turned = Eye {
			pose: Affine3A::from_rotation_y(0.3),
			fov: WIDE,
		};
		let ahead = turned.pose.transform_vector3a(Vec3A::NEG_Z);
		assert!(turned.project(ahead).unwrap().distance(vec2(0.5, 0.5)) < 1e-5);
	}

	/// 200 x 200 with a gradient: red grows to the right, green grows down
	fn gradient() -> Rgb {
		let mut data = vec![];
		for y in 0..200u32 {
			for x in 0..200u32 {
				data.extend([x as u8, y as u8, 7]);
			}
		}
		Rgb::new(200, 200, data).unwrap()
	}

	#[test]
	fn cuts_out_exactly_the_frame() {
		let q = [vec2(0.25, 0.25), vec2(0.75, 0.25), vec2(0.75, 0.5), vec2(0.25, 0.5)];
		let c = crop(&gradient(), &q, 2.0).unwrap();
		assert_eq!((c.width, c.height), (100, 50));
		let px = |x: usize, y: usize| &c.data[(y * 100 + x) * 3..][..3];
		assert_eq!(px(0, 0), [50, 50, 7]);
		assert_eq!(px(99, 0), [149, 50, 7]);
		assert_eq!(px(0, 49), [50, 99, 7]);
		assert_eq!(px(99, 49), [149, 99, 7]);
	}

	#[test]
	fn a_rolled_frame_is_straightened() {
		// the head is upright, the hands hold the frame at 90 degrees: the photo's "up" is the world's left
		let eye = Eye { pose: head(), fov: WIDE };
		let aim = eye.pose.translation;
		let frame = Frame {
			center: aim + Vec3A::new(0.0, 0.0, -1.0),
			right: Vec3A::Y,
			up: Vec3A::NEG_X,
			size: vec2(0.8, 0.4),
		};
		let q = quad(&frame, aim, &eye).unwrap();
		let c = crop(&gradient(), &q, 2.0).unwrap();
		assert_eq!((c.width, c.height), (80, 40));
		let first = &c.data[..3];
		let last = &c.data[c.data.len() - 3..];
		// top left of the photo = left and low in the world
		assert!(first[0].abs_diff(80) <= 1 && first[1].abs_diff(139) <= 1, "{first:?}");
		assert!(last[0].abs_diff(119) <= 1 && last[1].abs_diff(60) <= 1, "{last:?}");
	}

	#[test]
	fn a_frame_past_the_edge_keeps_what_is_seen() {
		let q = [vec2(0.5, 0.25), vec2(1.5, 0.25), vec2(1.5, 0.75), vec2(0.5, 0.75)];
		let c = crop(&gradient(), &q, 2.0).unwrap();
		assert!((98..=101).contains(&c.width) && (99..=101).contains(&c.height), "{} {}", c.width, c.height);
		assert_eq!(&c.data[..3], [100, 50, 7]);
		let gone = q.map(|p| p + vec2(3.0, 0.0));
		assert_eq!(crop(&gradient(), &gone, 2.0), None);
		assert_eq!(crop(&gradient(), &[vec2(0.5, 0.5); 4], 2.0), None);
		assert_eq!(crop(&gradient(), &q, f32::NAN), None);
	}

	#[test]
	fn the_eye_she_aims_with_decides() {
		let half = 0.032;
		let eye = |x: f32| Eye {
			pose: Affine3A::from_translation(vec3(x, 1.6, 0.0)),
			fov: WIDE,
		};
		let eyes = [eye(-half), eye(half)];
		assert!(aim_point(&eyes, AimEye::Both).x.abs() < 1e-6);
		// a frame straight ahead of the right eye: what is in the middle of it for that eye has to be in the
		// middle of the photo from the left eye's picture too
		let aim = aim_point(&eyes, AimEye::Right);
		let frame = Frame {
			center: aim + Vec3A::new(0.0, 0.0, -0.45),
			right: Vec3A::X,
			up: Vec3A::Y,
			size: vec2(0.2, 0.1),
		};
		let middle = |eye: &Eye| {
			let q = quad(&frame, aim, eye).unwrap();
			(q[0] + q[2]) * 0.5
		};
		assert!(middle(&eyes[1]).distance(vec2(0.5, 0.5)) < 1e-5);
		for (metres, most) in [(1.0, 1.9), (LIKELY_DISTANCE, 0.1), (5.0, 1.9), (1000.0, 1.9)] {
			let seen = eyes[0].project(aim + Vec3A::new(0.0, 0.0, -metres) - eyes[0].pose.translation).unwrap();
			// (the picture is 2 wide in tangents)
			let off = (middle(&eyes[0]).distance(seen) * 2.0).atan().to_degrees();
			assert!(off < most, "{metres} m: {off} degrees");
		}
		assert_eq!(AimEye::default(), AimEye::Right);
	}

	#[test]
	fn smaller_copy_and_brightness() {
		let s = gradient().shrunk(50);
		assert_eq!((s.width, s.height), (50, 50));
		// average of 0,1,2,3 is 1.5
		assert!(s.data[0].abs_diff(1) <= 1 && s.data[1].abs_diff(1) <= 1);
		assert_eq!(gradient().shrunk(500), gradient());
		let g = Rgb::new(2, 1, vec![255, 255, 255, 0, 0, 0]).unwrap().gray();
		assert_eq!(g, [255, 0]);
		assert_eq!(Rgb::new(2, 2, vec![0; 3]), None);
	}
}
