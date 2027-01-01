//! «Кімната»: own walls and furniture that glow when the headset, a controller or a tracker comes near.
//! Everything is kept in the frame of the room (floor level y = 0) and saved to `room.json`; where that
//! frame is in the play space of this moment is worked out in `room_frame`.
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
	("chair", "Стілець"),
	("small", "Дрібниця"),
	("door", "Двері"),
	("window", "Вікно"),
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
	/// where the item came from: None = drawn by hand, `SOURCE_HF_IMPORT` = imported from RUBY's room
	#[serde(default)]
	pub source: Option<String>,
	/// which point of the thing the first touch meant when it was drawn (kept for «Перемалювати»)
	#[serde(default)]
	pub anchor: Anchor,
	/// the bottom of this thing was rounded to the floor (only things imported from RUBY's room)
	#[serde(default)]
	pub snap_to_floor: bool,
	/// a desk: only the board on top is there, the legs of the user go under it
	#[serde(default)]
	pub legroom: bool,
	/// own look; None = inherit from the folder (or the default look)
	#[serde(default)]
	pub style: Option<Style>,
	/// the folder the thing is in (None = top level)
	#[serde(default)]
	pub folder: Option<u32>,
	/// place among the things of the same folder (or the top level)
	#[serde(default)]
	pub order: i32,
}

/// `RoomItem::source` of things imported from RUBY's «Home Fortress» room file
pub const SOURCE_HF_IMPORT: &str = "hf-import";

/// `RoomItem::source` of the walls derived from the corner chain («Стіни по кутах»)
pub const SOURCE_CHAIN: &str = "chain";

pub use crate::room_style::{Folder, Pattern, Style, effective_opacity, effective_style, item_enabled};
pub use crate::room_edit::{Anchor, GeomHistory, Handle, MIN_SIZE, box_vertical, drag_face, handle_world};
pub use crate::room_import::{ImportReport, import_hf_room};
use crate::room_chain::{AddResult, Chain, History, Reject};

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct RoomData {
	/// where the room stands in the raw tracking space, per runtime ("monado", "steamvr"); see `room_frame`
	#[serde(default)]
	pub frames: std::collections::BTreeMap<String, Affine3A>,
	/// where the base stations were when the room was drawn (to notice that everything has drifted)
	#[serde(default)]
	pub stations: crate::room_align::Stations,
	/// the room setup of SteamVR at that moment: Monado places its space by it
	#[serde(default)]
	pub setup: Option<Affine3A>,
	pub items: Vec<RoomItem>,
	pub next_id: u32,
	/// «show all / hide all» button on the watch
	pub show_all: bool,
	pub default_distance: f32,
	pub wall_height: f32,
	pub haptics: bool,
	/// the real room is shown through the headset cameras near a wall
	#[serde(default = "default_true")]
	pub camera: bool,
	/// corners of the room drawn by touching (the walls of it are derived items with `SOURCE_CHAIN`)
	#[serde(default)]
	pub chain: Chain,
	/// «Прямі кути»: new walls snap to right angles and 1 cm lengths
	#[serde(default = "default_true")]
	pub ortho: bool,
	/// the anchor the next drawn box gets (the buttons «Низ / Центр / Верх» before «Додати»)
	#[serde(default)]
	pub next_anchor: Anchor,
	/// folders of things (look, switch and brightness shared by their things)
	#[serde(default)]
	pub folders: Vec<Folder>,
	#[serde(default = "default_one")]
	pub next_folder_id: u32,
}

fn default_one() -> u32 {
	1
}

fn default_true() -> bool {
	true
}

impl Default for RoomData {
	fn default() -> Self {
		Self {
			frames: Default::default(),
			stations: Default::default(),
			setup: None,
			items: Vec::new(),
			next_id: 1,
			show_all: true,
			default_distance: 0.6,
			wall_height: 2.5,
			haptics: true,
			camera: true,
			chain: Chain::default(),
			ortho: true,
			folders: Vec::new(),
			next_folder_id: 1,
			next_anchor: Anchor::Bottom,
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

/// how thick the board of a desk with room for the legs is, metres
const BOARD: f32 = 0.12;

impl RoomItem {
	/// where the solid part of a box begins above its own floor
	fn low(&self) -> f32 {
		if self.legroom && self.kind == RoomKind::Box { (self.size[1] - BOARD).max(0.0) } else { 0.0 }
	}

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
				let (top, h) = (h, h - self.low());
				let half = Vec3::new(w * 0.5, top - h * 0.5, d * 0.5);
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
						local: Affine3A::from_rotation_translation(q(Vec3::X, -pi2), Vec3::new(0.0, top, 0.0)),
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
				let c = Vec3A::new(q.x.clamp(-w * 0.5, w * 0.5), q.y.clamp(self.low(), h), q.z.clamp(-d * 0.5, d * 0.5));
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

// ---- grid of a face ----

/// a grid cell is about this big on a face, metres
pub const GRID_CELL_M: f32 = 0.25;
/// a grid cell is about this big in the texture, pixels
pub const GRID_CELL_PX: f32 = 32.0;
/// a face never gets more cells than this along its longer side (keeps the texture small)
const GRID_MAX_CELLS: f32 = 60.0;
/// the thinnest cell is never thinner than this many pixels
const GRID_MIN_CELL_PX: f32 = 8.0;
/// the texture is never longer than this (the panel clamps at 2048)
const GRID_MAX_TEXTURE_PX: f32 = 2000.0;

/// How to draw one face as a texture on an overlay.
/// An overlay scale is its LONGER side (WayVR: aspect < 1 -> scale is the height, else the width),
/// so the texture aspect must equal width / height of the face and the scale must be max(width, height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FaceGrid {
	pub cols: usize,
	pub rows: usize,
	/// texture width / height = face width / face height
	pub aspect: f32,
	/// pixels of one cell (x, y); cells are square on the face up to rounding
	pub cell_px: [f32; 2],
	/// uniform overlay scale that makes the quad exactly `width` x `height` metres
	pub scale: f32,
}

pub fn face_grid(width: f32, height: f32) -> FaceGrid {
	face_grid_cell(width, height, GRID_CELL_M)
}

/// The same with the cell size (metres) of a style
pub fn face_grid_cell(width: f32, height: f32, cell_m: f32) -> FaceGrid {
	let (w, h) = (width.max(0.01), height.max(0.01));
	let cell_m = if cell_m.is_finite() { cell_m.clamp(crate::room_style::CELL_M_MIN, crate::room_style::CELL_M_MAX) } else { GRID_CELL_M };
	let cell = cell_m.max(w.max(h) / GRID_MAX_CELLS);
	let cols = ((w / cell).round() as usize).max(1);
	let rows = ((h / cell).round() as usize).max(1);
	// cell size in metres on the face; pixels follow it so the texture has the face's proportions
	let mut px = [GRID_CELL_PX * (w / cols as f32) / cell, GRID_CELL_PX * (h / rows as f32) / cell];
	let k = (GRID_MIN_CELL_PX / px[0].min(px[1])).max(1.0);
	let k = k.min(GRID_MAX_TEXTURE_PX / (cols as f32 * px[0]).max(rows as f32 * px[1])).max(1.0);
	px = [px[0] * k, px[1] * k];
	FaceGrid { cols, rows, aspect: w / h, cell_px: px, scale: w.max(h) }
}

/// Overlay scale for a face of `width` x `height` metres whose texture has `aspect` (width / height).
/// Exact when `aspect` = width / height; otherwise the longer side of the texture is exact.
pub fn placement_scale(aspect: f32, width: f32, height: f32) -> f32 {
	if aspect >= 1.0 { width } else { height }
}

/// Nearest distance from `p` to an enabled item that `p` is NOT inside (inside = distance 0).
/// Used for the buzz: no vibration for things the hand has «entered».
pub fn nearest_outside(items: &[RoomItem], p: Vec3A) -> f32 {
	items
		.iter()
		.filter(|i| i.enabled)
		.map(|i| i.distance_to(p))
		.filter(|d| *d > 1e-4)
		.fold(f32::INFINITY, f32::min)
}

// ---- shared store (the settings tab and the room overlays are in one process) ----

#[derive(Clone, Debug, PartialEq)]
pub enum RoomAction {
	None,
	/// hold the trigger and drag along the wall
	AddWall { name: String, icon: String },
	/// touch two opposite top corners
	AddBox { name: String, icon: String },
	/// two opposite corners of the TOP are touched, the box reaches the floor (the simple menu)
	AddOnFloor { name: String, icon: String },
	/// the same, for an existing item (id)
	Redraw(u32),
	RedrawOnFloor(u32),
	/// one step back / out of whatever is being drawn (the simple menu)
	StepBack,
	Leave,
	/// drag the faces of a finished box by handles («Змінити»)
	EditBox(u32),
	/// hold the trigger or the grip: the thing goes with the hand («Перенести»)
	Carry(u32),
	/// leave the handle editing («Готово»)
	EditDone,
	/// «Стіни по кутах»: start the mode (touch a corner + trigger)
	ChainStart,
	/// «Обвести»: hold the trigger and go along the walls
	TraceStart,
	ChainStop,
	/// join the last corner to the first one
	ChainClose,
	ChainUndo,
	ChainRedo,
	/// the next trigger touch (ceiling) sets the height of the chain walls
	ChainHeight,
	/// «Повернути кімнату на місце»: touch two real corners
	Align,
	/// take the last «Повернути на місце» back
	AlignUndo,
	/// put back the copy of the room that was made before the last drawing
	RestoreCopy,
}

static STORE: LazyLock<Mutex<RoomData>> = LazyLock::new(|| Mutex::new(load()));
static ACTION: Mutex<RoomAction> = Mutex::new(RoomAction::None);
static VERSION: AtomicU64 = AtomicU64::new(1);
static CHAIN_HISTORY: Mutex<History> = Mutex::new(History::new());
static GEOM_HISTORY: Mutex<GeomHistory> = Mutex::new(GeomHistory::new());
static CHAIN_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CHAIN_HINT: Mutex<String> = Mutex::new(String::new());

fn path() -> std::path::PathBuf {
	config_io::get_config_root().join("room.json")
}

fn load() -> RoomData {
	let Ok(text) = std::fs::read_to_string(path()) else { return RoomData::default() };
	match serde_json::from_str::<RoomData>(&text) {
		Ok(mut d) => {
			if d.frames.is_empty()
				&& let Some(y) = crate::room_frame::lower_to_floor(&mut d)
			{
				log::warn!("room: the saved room hung {y:.2} m above the floor, it was put down");
				let _ = std::fs::write(path().with_extension("json.before-floor"), &text);
			}
			d
		}
		Err(e) => {
			// never lose a room silently: keep the unreadable file next to the new one
			log::warn!("room.json is unreadable ({e}); a copy is kept as room.json.broken");
			let _ = std::fs::write(path().with_extension("json.broken"), &text);
			RoomData::default()
		}
	}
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
	sync_chain_walls(&mut g);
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

/// Positions of the trackers (play space), filled by the backends every frame
static TRACKERS: Mutex<Vec<Vec3A>> = Mutex::new(Vec::new());

pub fn set_tracker_points(points: Vec<Vec3A>) {
	*TRACKERS.lock().unwrap() = points;
}

pub fn tracker_points() -> Vec<Vec3A> {
	TRACKERS.lock().unwrap().clone()
}

// ---- where the room is ----

/// Every frame, from the backends. `offset`: the play space in the raw tracking space now; `home`: the same
/// when nobody has moved the space. A room this runtime has not seen yet is put where the home space is.
pub fn set_space(runtime: &str, offset: &Affine3A, home: &Affine3A) {
	use crate::room_frame as rf;
	if !rf::sane(offset) {
		return;
	}
	let frame = STORE.lock().unwrap().frames.get(runtime).copied();
	let frame = match frame {
		Some(f) if rf::sane(&f) => f,
		_ => {
			let f = rf::level(if rf::sane(home) { home } else { offset });
			edit(|d| d.frames.insert(runtime.to_string(), f));
			f
		}
	};
	*RUNTIME.lock().unwrap() = runtime.to_string();
	rf::set_view(rf::view_of(offset, &frame));
}

static RUNTIME: Mutex<String> = Mutex::new(String::new());
static ALIGN_UNDO: Mutex<Vec<(String, Affine3A)>> = Mutex::new(Vec::new());

/// Move the whole room: `fix` maps the touched points (room frame) onto the drawn ones
pub fn align(fix: &Affine3A) {
	let rt = RUNTIME.lock().unwrap().clone();
	edit(|d| {
		if let Some(f) = d.frames.get_mut(&rt) {
			ALIGN_UNDO.lock().unwrap().push((rt.clone(), *f));
			*f = crate::room_frame::level(&(*f * fix.inverse()));
		}
	});
	// the other runtime was not touched: the stations are the only witness for it
	if let Some((_, moves)) = stations_state() {
		edit(|d| move_frames(d, &moves, Some(&rt)));
	}
	remember_stations();
}

/// where a runtime's space has gone since the stations were remembered: (Monado, SteamVR)
type Moves = [Affine3A; 2];

fn move_frames(d: &mut RoomData, moves: &Moves, except: Option<&str>) {
	for (rt, f) in &mut d.frames {
		if Some(rt.as_str()) != except {
			*f = crate::room_frame::level(&(moves[usize::from(rt == "steamvr")] * *f));
		}
	}
}

/// What the stations say, and the moves when the whole space has gone
fn stations_state() -> Option<(crate::room_align::Drift, Moves)> {
	use crate::room_align::{Drift, stations_move};
	let (then, setup_then, rt) = {
		let g = STORE.lock().unwrap();
		(g.stations.clone(), g.setup, RUNTIME.lock().unwrap().clone())
	};
	let (now, setup_now) = read_stations()?;
	let (drift, m) = stations_move(&then, &now);
	let m = m.unwrap_or(Affine3A::IDENTITY);
	let monado = match (setup_then, setup_now) {
		(Some(a), Some(b)) => b * m * a.inverse(),
		(_, Some(b)) => b * m * b.inverse(),
		_ => m,
	};
	let moves = [monado, m];
	// the stations stand still, but the room setup of SteamVR was done again: Monado's space has gone
	if drift == Drift::Still && rt != "steamvr" {
		let f = STORE.lock().unwrap().frames.get(&rt).copied().unwrap_or(Affine3A::IDENTITY);
		let far = monado.transform_point3a(f.translation).distance(f.translation);
		if far > 0.03 {
			return Some((Drift::Room(far), moves));
		}
	}
	Some((drift, moves))
}

/// more than this is not a bumped station: better to touch the corners
const FOLLOW_MAX: f32 = 1.5;

/// How far (m) the stations say the room has to be moved; None = they do not know or nothing has moved
pub fn stations_offer() -> Option<f32> {
	match stations_state()?.0 {
		crate::room_align::Drift::Room(m) if m < FOLLOW_MAX => Some(m),
		_ => None,
	}
}

/// Move the room with the stations. `align_undo` takes it back
pub fn follow_stations() -> bool {
	if stations_offer().is_none() {
		return false;
	}
	let Some((_, moves)) = stations_state() else { return false };
	let rt = RUNTIME.lock().unwrap().clone();
	edit(|d| {
		if let Some(f) = d.frames.get(&rt) {
			ALIGN_UNDO.lock().unwrap().push((rt.clone(), *f));
		}
		move_frames(d, &moves, None);
	});
	remember_stations();
	true
}

pub fn align_undo() -> bool {
	let Some((rt, f)) = ALIGN_UNDO.lock().unwrap().pop() else { return false };
	edit(|d| d.frames.insert(rt, f));
	true
}

fn read_stations() -> Option<(crate::room_align::Stations, Option<Affine3A>)> {
	let home = std::env::var("HOME").ok()?;
	let t = std::fs::read_to_string(format!("{home}/.local/share/Steam/config/lighthouse/lighthousedb.json")).ok()?;
	let ch = std::fs::read_to_string(format!("{home}/.local/share/Steam/config/chaperone_info.vrchap")).ok();
	Some((crate::room_align::parse_stations(&t)?, ch.and_then(|c| crate::room_align::parse_setup(&t, &c))))
}

/// The room is right now: remember where the base stations are
pub fn remember_stations() {
	if let Some((s, setup)) = read_stations() {
		edit(|d| (d.stations, d.setup) = (s, setup));
	}
}

/// Have the base stations moved since the room was drawn? Reads a small file: not for every frame
pub fn check_stations() -> crate::room_align::Drift {
	stations_state().map_or(crate::room_align::Drift::Unknown, |s| s.0)
}

// ---- copies ----

const COPIES: usize = 10;

fn copies_dir() -> std::path::PathBuf {
	config_io::get_config_root().join("room-copies")
}

fn copies() -> Vec<std::path::PathBuf> {
	let mut v: Vec<_> = std::fs::read_dir(copies_dir()).map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect()).unwrap_or_default();
	v.sort();
	v
}

/// Before every drawing: a copy of the room, the last few are kept
pub fn make_copy() {
	let d = snapshot();
	if d.items.is_empty() && d.chain.is_empty() {
		return;
	}
	let Ok(t) = serde_json::to_string_pretty(&d) else { return };
	let mut old = copies();
	if old.last().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|l| l == t) {
		return;
	}
	let name = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S%.3f.json").to_string();
	let _ = std::fs::create_dir_all(copies_dir());
	if std::fs::write(copies_dir().join(name), t).is_ok() {
		while old.len() >= COPIES {
			let _ = std::fs::remove_file(old.remove(0));
		}
	}
}

/// Put the newest copy that differs from the room of now back. The room of now becomes a copy itself, so
/// pressing again returns it.
pub fn restore_copy() -> bool {
	let now = snapshot();
	let now_t = serde_json::to_string_pretty(&now).unwrap_or_default();
	let Some((p, d)) = copies().into_iter().rev().find_map(|p| {
		let t = std::fs::read_to_string(&p).ok()?;
		if t == now_t { None } else { serde_json::from_str::<RoomData>(&t).ok().map(|d| (p, d)) }
	}) else {
		return false;
	};
	let _ = std::fs::remove_file(p);
	make_copy();
	edit(|cur| {
		let next_id = cur.next_id.max(d.next_id);
		// where the room stands belongs to now (it may have been put right since), not to the copy
		let (frames, stations, setup) = (std::mem::take(&mut cur.frames), std::mem::take(&mut cur.stations), cur.setup);
		*cur = d;
		cur.next_id = next_id;
		cur.frames = frames;
		cur.stations = stations;
		cur.setup = setup;
	});
	CHAIN_HISTORY.lock().unwrap().clear();
	geometry_history_clear();
	true
}

// ---- corner chain («Стіни по кутах») ----

/// Make the derived chain walls match the chain: stable ids (so overlays are not rebuilt), names / opacity
/// the user changed are kept, surplus walls are removed. Called by `edit`, idempotent.
pub fn sync_chain_walls(d: &mut RoomData) {
	if d.chain.wall_ids.is_empty() && d.chain.verts.len() < 2 {
		return;
	}
	let h = d.chain.height.unwrap_or(d.wall_height);
	let walls = d.chain.walls(h);
	while d.chain.wall_ids.len() < walls.len() {
		d.chain.wall_ids.push(d.next_id);
		d.next_id += 1;
	}
	for gone in d.chain.wall_ids.split_off(walls.len()) {
		d.items.retain(|i| i.id != gone);
	}
	for (n, (pose, size)) in walls.into_iter().enumerate() {
		let id = d.chain.wall_ids[n];
		if let Some(it) = d.items.iter_mut().find(|i| i.id == id) {
			it.pose = pose;
			it.size = size;
		} else {
			let dist = d.default_distance;
			d.items.push(RoomItem {
				id,
				name: format!("Стіна {}", n + 1),
				icon: "wall".into(),
				kind: RoomKind::Wall,
				enabled: true,
				opacity: 0.8,
				distance: dist,
				pose,
				size,
				source: Some(SOURCE_CHAIN.to_string()),
				anchor: Anchor::Bottom,
				snap_to_floor: false,
				legroom: false,
				style: None,
				folder: None,
				order: 0,
			});
		}
	}
}

/// Turn the chain walls into ordinary hand-drawn walls and forget the chain (they are no longer derived).
pub fn detach_chain(d: &mut RoomData) {
	for it in &mut d.items {
		if it.source.as_deref() == Some(SOURCE_CHAIN) {
			it.source = None;
		}
	}
	d.chain = Chain::default();
}

/// Start a new chain: the walls of an old closed one stay as ordinary walls
pub fn chain_new() {
	edit(detach_chain);
	CHAIN_HISTORY.lock().unwrap().clear();
}

/// Run a chain change; it is one undo step only if `f` says it changed something
fn chain_change<R>(f: impl FnOnce(&mut Chain) -> (bool, R)) -> R {
	let mut hist = CHAIN_HISTORY.lock().unwrap();
	edit(|d| {
		let before = d.chain.state();
		let (changed, r) = f(&mut d.chain);
		if changed {
			hist.commit(before);
		}
		r
	})
}

/// A touch at the floor point (x, z): a new corner, or closing near the first corner
pub fn chain_add_point(x: f32, z: f32) -> AddResult {
	let ortho = snapshot().ortho;
	chain_change(|c| {
		let r = c.add_point([x, z], ortho);
		(matches!(r, AddResult::Added | AddResult::Closed), r)
	})
}

/// A line drawn along the walls, one undo step. True: the room is closed
pub fn chain_traced(corners: Vec<[f32; 2]>) -> bool {
	let ortho = snapshot().ortho;
	chain_change(|c| (true, c.traced(corners, ortho)))
}

pub fn chain_close() -> Result<(), Reject> {
	let ortho = snapshot().ortho;
	chain_change(|c| {
		let r = c.close(ortho);
		(r.is_ok(), r)
	})
}

/// Height of all chain walls (a touch of the ceiling); clamped to 1..6 m
pub fn chain_set_height(h: f32) {
	chain_change(|c| {
		c.set_height(h);
		(true, ())
	});
}

/// Carry corner `i` to (x, z); false if a wall would get too short
pub fn chain_move_vertex(i: usize, x: f32, z: f32) -> bool {
	chain_change(|c| {
		let r = c.move_vertex(i, [x, z]);
		(r, r)
	})
}

pub fn chain_undo() -> bool {
	let mut hist = CHAIN_HISTORY.lock().unwrap();
	edit(|d| hist.undo(&mut d.chain))
}

pub fn chain_redo() -> bool {
	let mut hist = CHAIN_HISTORY.lock().unwrap();
	edit(|d| hist.redo(&mut d.chain))
}

pub fn chain_can_undo() -> bool {
	CHAIN_HISTORY.lock().unwrap().can_undo()
}

pub fn chain_can_redo() -> bool {
	CHAIN_HISTORY.lock().unwrap().can_redo()
}

/// Set the geometry of an item as one undo step (a handle drag, a redraw). False if there is no such item.
pub fn set_geometry(id: u32, pose: Affine3A, size: [f32; 3]) -> bool {
	let mut hist = GEOM_HISTORY.lock().unwrap();
	edit(|d| {
		let Some(it) = d.items.iter_mut().find(|i| i.id == id) else { return false };
		hist.push(id, it.pose, it.size);
		it.pose = pose;
		it.size = size;
		true
	})
}

/// Take the last geometry edit back. False if there is nothing to take back.
pub fn geometry_undo() -> bool {
	let mut hist = GEOM_HISTORY.lock().unwrap();
	while let Some((id, pose, size)) = hist.pop() {
		// an item that was deleted meanwhile is skipped
		let done = edit(|d| match d.items.iter_mut().find(|i| i.id == id) {
			Some(it) => {
				it.pose = pose;
				it.size = size;
				true
			}
			None => false,
		});
		if done {
			return true;
		}
	}
	false
}

/// the editing session starts / ends: the old steps no longer apply
pub fn geometry_history_clear() {
	GEOM_HISTORY.lock().unwrap().clear();
}

/// «Стіни по кутах» is running (set by the room overlay; the settings tab shows it)
pub fn chain_mode() -> bool {
	CHAIN_MODE.load(Ordering::Relaxed)
}

pub fn set_chain_mode(on: bool) {
	CHAIN_MODE.store(on, Ordering::Relaxed);
}

/// the hint line for the user, e.g. «Торкнись кута і натисни тригер»
pub fn chain_hint() -> String {
	CHAIN_HINT.lock().unwrap().clone()
}

pub fn set_chain_hint(s: &str) {
	let mut g = CHAIN_HINT.lock().unwrap();
	if *g != s {
		*g = s.to_string();
	}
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
			source: None,
			anchor: Anchor::Bottom,
			snap_to_floor: false,
			legroom: false,
				style: None,
				folder: None,
				order: 0,
		});
		id
	})
}

/// Put an imported set into the room, replacing the earlier import. Returns how many items were added.
pub fn add_imported(items: Vec<RoomItem>) -> usize {
	edit(|d| {
		d.items.retain(|i| i.source.as_deref() != Some(SOURCE_HF_IMPORT));
		let n = items.len();
		for mut it in items {
			it.id = d.next_id;
			d.next_id += 1;
			it.distance = d.default_distance;
			it.source = Some(SOURCE_HF_IMPORT.to_string());
			d.items.push(it);
		}
		n
	})
}

/// Remove everything that was imported. Returns how many items were removed.
pub fn remove_imported() -> usize {
	edit(|d| {
		let before = d.items.len();
		d.items.retain(|i| i.source.as_deref() != Some(SOURCE_HF_IMPORT));
		before - d.items.len()
	})
}

/// Move / turn the imported set: dx, dz in metres (play space), dyaw in radians
/// (positive = counter-clockwise seen from above) about the centre of the set.
pub fn shift_imported(dx: f32, dz: f32, dyaw: f32) -> usize {
	edit(|d| shift_items(&mut d.items, dx, dz, dyaw))
}

/// The pure part of `shift_imported`: returns how many items moved
pub fn shift_items(items: &mut [RoomItem], dx: f32, dz: f32, dyaw: f32) -> usize {
	let moved: Vec<usize> = (0..items.len())
		.filter(|i| items[*i].source.as_deref() == Some(SOURCE_HF_IMPORT))
		.collect();
	if moved.is_empty() {
		return 0;
	}
	let mut c = glam::Vec3::ZERO;
	for i in &moved {
		c += glam::Vec3::from(items[*i].pose.translation);
	}
	c /= moved.len() as f32;
	let c = glam::Vec3::new(c.x, 0.0, c.z);
	// turn about the centre of the set, then slide
	let m = Affine3A::from_translation(glam::Vec3::new(dx, 0.0, dz))
		* Affine3A::from_translation(c)
		* Affine3A::from_rotation_y(dyaw)
		* Affine3A::from_translation(-c);
	for i in &moved {
		items[*i].pose = m * items[*i].pose;
	}
	moved.len()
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
			source: None,
			anchor: Anchor::Bottom,
			snap_to_floor: false,
			legroom: false,
				style: None,
				folder: None,
				order: 0,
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

	/// what an overlay really shows: (width, height) in metres for a texture `aspect` and uniform `scale`
	/// (same rule as the OpenXR / OpenVR backends: the scale is the longer side)
	fn shown_size(aspect: f32, scale: f32) -> (f32, f32) {
		if aspect < 1.0 { (scale * aspect, scale) } else { (scale, scale / aspect) }
	}

	#[test]
	fn face_grid_tall_wide_square() {
		// wall 1 m long x 2.5 m high: taller than wide
		let g = face_grid(1.0, 2.5);
		assert_eq!((g.cols, g.rows), (4, 10));
		assert!(g.aspect < 1.0 && (g.aspect - 0.4).abs() < 1e-6);
		assert!((g.scale - 2.5).abs() < 1e-6);
		let (w, h) = shown_size(g.aspect, g.scale);
		assert!((w - 1.0).abs() < 1e-5 && (h - 2.5).abs() < 1e-5);
		// the old code drew this one 0.4 x 1 m
		// wide: 4 m x 2.5 m
		let g = face_grid(4.0, 2.5);
		assert_eq!((g.cols, g.rows), (16, 10));
		let (w, h) = shown_size(g.aspect, g.scale);
		assert!((w - 4.0).abs() < 1e-5 && (h - 2.5).abs() < 1e-5);
		// square
		let g = face_grid(0.5, 0.5);
		assert_eq!((g.cols, g.rows), (2, 2));
		assert!((g.aspect - 1.0).abs() < 1e-6 && (g.scale - 0.5).abs() < 1e-6);
		let (w, h) = shown_size(g.aspect, g.scale);
		assert!((w - 0.5).abs() < 1e-5 && (h - 0.5).abs() < 1e-5);
	}

	#[test]
	fn face_grid_texture_has_face_proportions() {
		for (w, h) in [(1.0f32, 2.5f32), (4.0, 2.5), (0.37, 0.41), (3.0, 0.04), (0.14, 0.14), (9.9, 2.6)] {
			let g = face_grid(w, h);
			let tex = (g.cols as f32 * g.cell_px[0]) / (g.rows as f32 * g.cell_px[1]);
			assert!((tex / (w / h) - 1.0).abs() < 1e-4, "{w}x{h}: texture aspect {tex}");
			// a cell on the face is close to a square
			let (cw, ch) = (w / g.cols as f32, h / g.rows as f32);
			assert!(cw / ch < 3.5 && ch / cw < 3.5 || h < 0.1, "{w}x{h}: cell {cw}x{ch}");
		}
	}

	#[test]
	fn face_grid_floor_ghost_line_is_thin() {
		// the preview line on the floor: 3 m x 0.04 m used to come out ~0.25 m high
		let g = face_grid(3.0, 0.04);
		assert_eq!(g.rows, 1);
		let (w, h) = shown_size(g.aspect, g.scale);
		assert!((w - 3.0).abs() < 1e-4 && (h - 0.04).abs() < 1e-4, "{w} x {h}");
		assert!(g.cell_px[1] >= 8.0 - 1e-3);
	}

	#[test]
	fn face_grid_long_wall_stays_small() {
		let g = face_grid(30.0, 2.5);
		assert!(g.cols <= 60);
		assert!(g.cols as f32 * g.cell_px[0] <= 2000.0 + 1.0);
		let (w, h) = shown_size(g.aspect, g.scale);
		assert!((w - 30.0).abs() < 1e-3 && (h - 2.5).abs() < 1e-3);
	}

	#[test]
	fn placement_scale_uses_longer_side() {
		assert_eq!(placement_scale(0.4, 1.0, 2.5), 2.5);
		assert_eq!(placement_scale(1.6, 4.0, 2.5), 4.0);
		assert_eq!(placement_scale(1.0, 0.5, 0.5), 0.5);
		// a texture that is a bit off: the longer side stays exact
		let (w, h) = shown_size(0.45, placement_scale(0.45, 1.0, 2.5));
		assert!((h - 2.5).abs() < 1e-6 && (w - 1.125).abs() < 1e-4);
	}

	#[test]
	fn nearest_outside_skips_boxes_we_are_inside() {
		let b = RoomItem { kind: RoomKind::Box, size: [2.0, 1.0, 2.0], pose: Affine3A::IDENTITY, ..wall() };
		let far_wall = RoomItem { pose: Affine3A::from_translation(Vec3::new(5.0, 0.0, 0.0)), ..wall() };
		let items = vec![b.clone(), far_wall];
		// inside the box: its 0 does not count, the wall is what is left
		let d = nearest_outside(&items, Vec3A::new(0.0, 0.5, 0.0));
		assert!(d > 0.5, "{d}");
		// outside the box: its distance counts
		assert!((nearest_outside(&items, Vec3A::new(1.1, 0.5, 0.0)) - 0.1).abs() < 1e-4);
		assert!(nearest_outside(&[b], Vec3A::new(0.0, 0.5, 0.0)).is_infinite());
	}

	#[test]
	fn old_room_json_without_source_loads() {
		let mut v = serde_json::to_value(wall()).unwrap();
		v.as_object_mut().unwrap().remove("source");
		let it: RoomItem = serde_json::from_value(v).unwrap();
		assert!(it.source.is_none());
	}

	#[test]
	fn old_room_json_without_chain_loads() {
		let v = serde_json::json!({"items": [], "next_id": 5, "show_all": true, "default_distance": 0.6, "wall_height": 2.5, "haptics": true});
		let d: RoomData = serde_json::from_value(v).unwrap();
		assert!(d.chain.is_empty() && d.ortho);
	}

	#[test]
	fn a_room_hanging_in_the_air_is_put_down() {
		let mut d = RoomData::default();
		for y in [8.668763, 8.668763] {
			let mut w = wall();
			w.pose.translation.y = y;
			d.items.push(w);
		}
		let mut b = wall();
		b.kind = RoomKind::Box;
		b.pose.translation.y = 9.4; // a shelf 0.73 m above the floor
		d.items.push(b);
		assert!((crate::room_frame::lower_to_floor(&mut d).unwrap() - 8.668763).abs() < 1e-5);
		assert!(d.items[0].pose.translation.y.abs() < 1e-5 && (d.items[2].pose.translation.y - 0.731237).abs() < 1e-4);
		assert!(crate::room_frame::lower_to_floor(&mut d).is_none());
	}

	#[test]
	fn chain_walls_are_derived_and_stable() {
		let mut d = RoomData::default();
		d.items.push(wall()); // an old hand-drawn wall stays untouched
		d.next_id = 10;
		for p in [[0.0, 0.0], [3.0, 0.0], [3.0, 2.0], [0.0, 2.0]] {
			d.chain.add_point(p, true);
		}
		sync_chain_walls(&mut d);
		let chain_walls = |d: &RoomData| d.items.iter().filter(|i| i.source.as_deref() == Some(SOURCE_CHAIN)).count();
		assert_eq!(chain_walls(&d), 3);
		assert_eq!(d.items.len(), 4);
		let ids = d.chain.wall_ids.clone();
		// the user renames a derived wall; closing keeps its id and name and adds the 4th wall
		d.items.iter_mut().find(|i| i.id == ids[0]).unwrap().name = "Моя".into();
		d.chain.close(true).unwrap();
		sync_chain_walls(&mut d);
		assert_eq!(chain_walls(&d), 4);
		assert_eq!(&d.chain.wall_ids[..3], &ids[..]);
		assert_eq!(d.items.iter().find(|i| i.id == ids[0]).unwrap().name, "Моя");
		// a global height change reaches the chain walls (no chain height set)
		d.wall_height = 2.8;
		sync_chain_walls(&mut d);
		assert!(d.items.iter().filter(|i| i.source.is_some()).all(|i| (i.size[1] - 2.8).abs() < 1e-6));
		// the chain height wins
		d.chain.set_height(2.2);
		sync_chain_walls(&mut d);
		assert!(d.items.iter().filter(|i| i.source.is_some()).all(|i| (i.size[1] - 2.2).abs() < 1e-6));
		// moving a corner moves both walls that share it
		d.chain.move_vertex(1, [3.5, -0.5]);
		sync_chain_walls(&mut d);
		let w0 = d.items.iter().find(|i| i.id == d.chain.wall_ids[0]).unwrap();
		let w1 = d.items.iter().find(|i| i.id == d.chain.wall_ids[1]).unwrap();
		let end0 = w0.pose.transform_point3(glam::Vec3::new(w0.size[0], 0.0, 0.0));
		assert!((end0.x - w1.pose.translation.x).abs() < 1e-4 && (end0.z - w1.pose.translation.z).abs() < 1e-4);
		// undo to 3 walls removes the closing wall item
		d.chain.verts.pop();
		d.chain.closed = false;
		sync_chain_walls(&mut d);
		assert_eq!(chain_walls(&d), 2);
		// detaching makes them ordinary walls
		detach_chain(&mut d);
		assert_eq!(chain_walls(&d), 0);
		assert_eq!(d.items.len(), 3);
		assert!(d.chain.is_empty());
	}

	#[test]
	fn shift_moves_only_imported_items() {
		let mut a = wall();
		a.source = Some(SOURCE_HF_IMPORT.into());
		a.pose = Affine3A::from_translation(Vec3::new(1.0, 0.0, 1.0));
		let mut b = a.clone();
		b.pose = Affine3A::from_translation(Vec3::new(3.0, 0.0, 1.0));
		let hand = wall(); // drawn by hand: stays
		let hand_pose = hand.pose;
		let mut items = vec![a, b, hand];
		assert_eq!(shift_items(&mut items, 0.05, -0.05, 0.0), 2);
		assert!((items[0].pose.translation.x - 1.05).abs() < 1e-6 && (items[0].pose.translation.z - 0.95).abs() < 1e-6);
		assert_eq!(items[2].pose, hand_pose);
		// a turn of 90 degrees about the centre (2, 1): the point (1, 1) goes to (2, 1 + 1) or (2, 1 - 1)
		let mut items2 = items.clone();
		items2[0].pose = Affine3A::from_translation(Vec3::new(1.0, 0.0, 1.0));
		items2[1].pose = Affine3A::from_translation(Vec3::new(3.0, 0.0, 1.0));
		shift_items(&mut items2, 0.0, 0.0, std::f32::consts::FRAC_PI_2);
		let (p0, p1) = (items2[0].pose.translation, items2[1].pose.translation);
		assert!((p0.x - 2.0).abs() < 1e-5 && (p1.x - 2.0).abs() < 1e-5);
		assert!(((p0.z - 1.0).abs() - 1.0).abs() < 1e-5 && (p0.z + p1.z - 2.0).abs() < 1e-5);
		// the centre did not move
		assert!(((p0.z + p1.z) * 0.5 - 1.0).abs() < 1e-5);
		// nothing imported -> nothing moves
		assert_eq!(shift_items(&mut [wall()], 1.0, 1.0, 1.0), 0);
	}
}
