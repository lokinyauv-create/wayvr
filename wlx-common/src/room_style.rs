//! «Кімната»: looks of the things and the folders that group them (pure logic, no GUI, no GPU).
//!
//! A thing has an own `Style` or inherits the one of its folder; the folder may have none either, then the
//! default look is used (= the look before styles existed). Folders and things are ordered by `order`
//! inside their group (a folder's things, or the things without a folder).
//! Created with Claude (AI).

use serde::{Deserialize, Serialize};

use crate::room::RoomItem;

/// How the lit part of a face is drawn
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Debug, Default)]
pub enum Pattern {
	/// a grid of framed cells (the original look)
	#[default]
	Cells,
	/// horizontal lines (every second row)
	Stripes,
	/// vertical lines (every second column)
	VStripes,
	/// a dot in every cell
	Dots,
	/// filled cells without frames
	Solid,
}

impl Pattern {
	pub const ALL: [Pattern; 5] = [Pattern::Cells, Pattern::Stripes, Pattern::VStripes, Pattern::Dots, Pattern::Solid];

	pub fn title(self) -> &'static str {
		match self {
			Pattern::Cells => "Клітинки",
			Pattern::Stripes => "Смужки",
			Pattern::VStripes => "Вертикально",
			Pattern::Dots => "Точки",
			Pattern::Solid => "Суцільне",
		}
	}
}

pub const LINE_PX_MIN: f32 = 1.0;
pub const LINE_PX_MAX: f32 = 6.0;
pub const CELL_M_MIN: f32 = 0.1;
pub const CELL_M_MAX: f32 = 1.0;

fn default_line_px() -> f32 {
	2.0
}
fn default_cell_m() -> f32 {
	crate::room::GRID_CELL_M
}
fn default_glow() -> f32 {
	1.0
}
fn default_fill() -> f32 {
	0.18
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Style {
	/// None = the primary colour of the theme (the original look)
	pub color: Option<[f32; 3]>,
	pub pattern: Pattern,
	/// frame / line thickness in texture pixels, 1..6
	pub line_px: f32,
	/// size of one cell on the face in metres, 0.1..1
	pub cell_m: f32,
	/// strength of the light, 0..1 (multiplies the brightness)
	pub glow: f32,
	/// how much the inside of a cell is filled, 0..1
	pub fill: f32,
}

impl Default for Style {
	fn default() -> Self {
		Self { color: None, pattern: Pattern::Cells, line_px: default_line_px(), cell_m: default_cell_m(), glow: default_glow(), fill: default_fill() }
	}
}

impl Style {
	/// Values brought into their ranges (a hand-edited file or a slider can give anything)
	pub fn clamped(mut self) -> Style {
		self.line_px = if self.line_px.is_finite() { self.line_px.round().clamp(LINE_PX_MIN, LINE_PX_MAX) } else { default_line_px() };
		self.cell_m = if self.cell_m.is_finite() { self.cell_m.clamp(CELL_M_MIN, CELL_M_MAX) } else { default_cell_m() };
		self.glow = if self.glow.is_finite() { self.glow.clamp(0.0, 1.0) } else { 1.0 };
		self.fill = if self.fill.is_finite() { self.fill.clamp(0.0, 1.0) } else { default_fill() };
		if let Some(c) = &mut self.color {
			for v in c.iter_mut() {
				*v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 };
			}
		}
		self
	}

	/// What is baked into the texture of a face (a change rebuilds the overlay through the planner):
	/// the pattern and the line thickness. The cell size is part of the grid (`cols` / `rows`); colour, light
	/// and fill are applied live and are not part of it.
	pub fn look_key(&self) -> u32 {
		let c = self.clamped();
		(c.pattern as u32) * 16 + c.line_px as u32
	}
}

/// Preset colours of the editor: (name, rgb)
pub const PRESET_COLORS: [(&str, [f32; 3]); 10] = [
	("Блакитний", [0.25, 0.65, 1.0]),
	("Синій", [0.2, 0.3, 1.0]),
	("Фіолетовий", [0.6, 0.3, 1.0]),
	("Рожевий", [1.0, 0.4, 0.75]),
	("Червоний", [1.0, 0.2, 0.2]),
	("Помаранчевий", [1.0, 0.55, 0.1]),
	("Жовтий", [1.0, 0.9, 0.2]),
	("Зелений", [0.25, 0.9, 0.35]),
	("М'ятний", [0.2, 0.95, 0.8]),
	("Білий", [1.0, 1.0, 1.0]),
];

fn default_brightness() -> f32 {
	1.0
}

fn default_true() -> bool {
	true
}

/// A folder of things: one switch, one look and one brightness factor for all of them
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Folder {
	pub id: u32,
	pub name: String,
	#[serde(default = "default_true")]
	pub open: bool,
	#[serde(default)]
	pub order: i32,
	/// the look all things of the folder inherit (a thing with an own style keeps its own)
	#[serde(default)]
	pub style: Option<Style>,
	/// off = nothing of the folder is shown
	#[serde(default = "default_true")]
	pub enabled: bool,
	/// multiplies the brightness of every thing of the folder, 0..1
	#[serde(default = "default_brightness")]
	pub brightness: f32,
}

impl Folder {
	pub fn new(id: u32, name: &str, order: i32) -> Folder {
		Folder { id, name: name.to_string(), open: true, order, style: None, enabled: true, brightness: 1.0 }
	}
}

fn folder_of<'a>(item: &RoomItem, folders: &'a [Folder]) -> Option<&'a Folder> {
	item.folder.and_then(|fid| folders.iter().find(|f| f.id == fid))
}

/// The look of a thing: its own style, else the one of its folder, else the default. Always within ranges.
pub fn effective_style(item: &RoomItem, folders: &[Folder]) -> Style {
	item.style.or_else(|| folder_of(item, folders).and_then(|f| f.style)).unwrap_or_default().clamped()
}

/// A thing is shown only if it is on and its folder (if it has one) is on
pub fn item_enabled(item: &RoomItem, folders: &[Folder]) -> bool {
	item.enabled && folder_of(item, folders).is_none_or(|f| f.enabled)
}

/// Brightest the grid of a thing gets: its own opacity times the brightness of the folder, 0..1
pub fn effective_opacity(item: &RoomItem, folders: &[Folder]) -> f32 {
	let k = folder_of(item, folders).map_or(1.0, |f| if f.brightness.is_finite() { f.brightness.clamp(0.0, 1.0) } else { 1.0 });
	(item.opacity * k).clamp(0.0, 1.0)
}

// ---- ordering and moving ----

/// Make `order` of everything 0, 1, 2 ... inside each group (a folder's things, the things without a folder, the
/// folders). The present order is kept; ties are broken by the position in the list.
pub fn normalize_order(items: &mut [RoomItem], folders: &mut [Folder]) {
	let mut groups: Vec<Option<u32>> = vec![None];
	groups.extend(folders.iter().map(|f| Some(f.id)));
	for g in groups {
		let mut idx: Vec<usize> = (0..items.len()).filter(|i| items[*i].folder == g).collect();
		idx.sort_by_key(|i| items[*i].order); // stable: ties keep the list order
		for (n, i) in idx.into_iter().enumerate() {
			items[i].order = n as i32;
		}
	}
	let mut idx: Vec<usize> = (0..folders.len()).collect();
	idx.sort_by_key(|i| folders[*i].order);
	for (n, i) in idx.into_iter().enumerate() {
		folders[i].order = n as i32;
	}
}

/// Things of a group in their order (`None` = without a folder)
pub fn items_in(items: &[RoomItem], folder: Option<u32>) -> Vec<&RoomItem> {
	let mut v: Vec<&RoomItem> = items.iter().filter(|i| i.folder == folder).collect();
	v.sort_by_key(|i| i.order); // stable
	v
}

/// Folders in their order
pub fn folders_sorted(folders: &[Folder]) -> Vec<&Folder> {
	let mut v: Vec<&Folder> = folders.iter().collect();
	v.sort_by_key(|f| f.order);
	v
}

/// Put a thing into a folder (`None` = out of any folder) as the last one there.
/// Returns false if the thing or the folder does not exist (nothing changes then).
pub fn move_item_to_folder(items: &mut [RoomItem], folders: &[Folder], id: u32, folder: Option<u32>) -> bool {
	if let Some(f) = folder
		&& !folders.iter().any(|x| x.id == f)
	{
		return false;
	}
	if !items.iter().any(|i| i.id == id) {
		return false;
	}
	let last = items.iter().filter(|i| i.folder == folder && i.id != id).map(|i| i.order).max().map_or(0, |m| m + 1);
	if let Some(it) = items.iter_mut().find(|i| i.id == id) {
		it.folder = folder;
		it.order = last;
	}
	true
}

/// Move a thing one place up (`delta` < 0) or down (`delta` > 0) inside its group. False if it cannot move.
pub fn move_item(items: &mut [RoomItem], id: u32, delta: i32) -> bool {
	let Some(me) = items.iter().find(|i| i.id == id) else { return false };
	let group = me.folder;
	let mut idx: Vec<usize> = (0..items.len()).filter(|i| items[*i].folder == group).collect();
	idx.sort_by_key(|i| items[*i].order);
	let Some(pos) = idx.iter().position(|i| items[*i].id == id) else { return false };
	let to = pos as i32 + delta.signum();
	if to < 0 || to >= idx.len() as i32 {
		return false;
	}
	idx.swap(pos, to as usize);
	for (n, i) in idx.into_iter().enumerate() {
		items[i].order = n as i32;
	}
	true
}

/// The same for a folder among the folders
pub fn move_folder(folders: &mut [Folder], id: u32, delta: i32) -> bool {
	let mut idx: Vec<usize> = (0..folders.len()).collect();
	idx.sort_by_key(|i| folders[*i].order);
	let Some(pos) = idx.iter().position(|i| folders[*i].id == id) else { return false };
	let to = pos as i32 + delta.signum();
	if to < 0 || to >= idx.len() as i32 {
		return false;
	}
	idx.swap(pos, to as usize);
	for (n, i) in idx.into_iter().enumerate() {
		folders[i].order = n as i32;
	}
	true
}

/// Remove a folder. Its things go to the top level (after the things already there), or are removed too when
/// `delete_items` is set. Returns the ids of the removed things; an empty list also when the folder is unknown.
pub fn delete_folder(items: &mut Vec<RoomItem>, folders: &mut Vec<Folder>, id: u32, delete_items: bool) -> Vec<u32> {
	if !folders.iter().any(|f| f.id == id) {
		return Vec::new();
	}
	let mut removed = Vec::new();
	if delete_items {
		items.retain(|i| {
			if i.folder == Some(id) {
				removed.push(i.id);
				false
			} else {
				true
			}
		});
	} else {
		let ids: Vec<u32> = items_in(items, Some(id)).iter().map(|i| i.id).collect();
		for tid in ids {
			move_item_to_folder(items, folders, tid, None);
		}
	}
	folders.retain(|f| f.id != id);
	normalize_order(items, folders);
	removed
}

// ---- bulk operations on the chosen things ----

/// Move all `ids` into the folder, in their current order. Returns how many moved.
pub fn move_items_to_folder(items: &mut [RoomItem], folders: &[Folder], ids: &[u32], folder: Option<u32>) -> usize {
	if let Some(f) = folder
		&& !folders.iter().any(|x| x.id == f)
	{
		return 0;
	}
	// keep the present order of the chosen ones: go through the list, not through `ids`
	let mut chosen: Vec<(Option<u32>, i32, u32)> = items.iter().filter(|i| ids.contains(&i.id)).map(|i| (i.folder, i.order, i.id)).collect();
	chosen.sort_by_key(|c| (c.0, c.1));
	let mut n = 0;
	for (_, _, id) in chosen {
		if move_item_to_folder(items, folders, id, folder) {
			n += 1;
		}
	}
	n
}

/// Give all `ids` the same own style (`None` = inherit again). Returns how many changed.
pub fn set_style_many(items: &mut [RoomItem], ids: &[u32], style: Option<Style>) -> usize {
	let style = style.map(|s| s.clamped());
	let mut n = 0;
	for it in items.iter_mut().filter(|i| ids.contains(&i.id)) {
		it.style = style;
		n += 1;
	}
	n
}

/// Switch all `ids` on or off. Returns how many changed.
pub fn set_enabled_many(items: &mut [RoomItem], ids: &[u32], on: bool) -> usize {
	let mut n = 0;
	for it in items.iter_mut().filter(|i| ids.contains(&i.id)) {
		it.enabled = on;
		n += 1;
	}
	n
}

/// Ids of the chosen things that still exist (a thing deleted since the choice is forgotten)
pub fn existing_ids(items: &[RoomItem], ids: &[u32]) -> Vec<u32> {
	items.iter().filter(|i| ids.contains(&i.id)).map(|i| i.id).collect()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::room::{Anchor, RoomKind};
	use glam::Affine3A;

	fn item(id: u32, folder: Option<u32>, order: i32) -> RoomItem {
		RoomItem {
			id,
			name: format!("t{id}"),
			icon: "wall".into(),
			kind: RoomKind::Wall,
			enabled: true,
			opacity: 0.8,
			distance: 0.6,
			pose: Affine3A::IDENTITY,
			size: [1.0, 1.0, 0.0],
			source: None,
			anchor: Anchor::Bottom,
			snap_to_floor: false,
			legroom: false,
			style: None,
			folder,
			order,
		}
	}

	fn red() -> Style {
		Style { color: Some([1.0, 0.0, 0.0]), pattern: Pattern::Dots, ..Style::default() }
	}

	#[test]
	fn style_own_then_folder_then_default() {
		let mut f = Folder::new(1, "f", 0);
		f.style = Some(Style { pattern: Pattern::Stripes, ..Style::default() });
		let folders = vec![f];
		let mut it = item(1, Some(1), 0);
		assert_eq!(effective_style(&it, &folders).pattern, Pattern::Stripes);
		it.style = Some(red());
		assert_eq!(effective_style(&it, &folders).pattern, Pattern::Dots);
		it.style = None;
		it.folder = None;
		assert_eq!(effective_style(&it, &folders), Style::default());
		// a folder that does not exist (deleted by hand in the file) is ignored
		it.folder = Some(99);
		assert_eq!(effective_style(&it, &folders), Style::default());
	}

	#[test]
	fn style_is_clamped() {
		let it = RoomItem { style: Some(Style { line_px: 40.0, cell_m: 0.0, glow: 5.0, fill: -1.0, ..Style::default() }), ..item(1, None, 0) };
		let s = effective_style(&it, &[]);
		assert_eq!((s.line_px, s.cell_m, s.glow, s.fill), (6.0, 0.1, 1.0, 0.0));
	}

	#[test]
	fn default_style_is_the_old_look() {
		let s = Style::default();
		assert_eq!((s.color, s.pattern, s.line_px, s.cell_m, s.glow), (None, Pattern::Cells, 2.0, crate::room::GRID_CELL_M, 1.0));
		assert!((s.fill - 0.18).abs() < 1e-6);
	}

	#[test]
	fn look_key_ignores_live_fields() {
		let a = Style::default();
		let b = Style { color: Some([0.0, 1.0, 0.0]), glow: 0.3, fill: 0.9, cell_m: 0.5, ..a };
		assert_eq!(a.look_key(), b.look_key());
		assert_ne!(a.look_key(), Style { pattern: Pattern::Dots, ..a }.look_key());
		assert_ne!(a.look_key(), Style { line_px: 4.0, ..a }.look_key());
	}

	#[test]
	fn folder_switch_and_brightness() {
		let mut f = Folder::new(1, "f", 0);
		let it = item(1, Some(1), 0);
		assert!(item_enabled(&it, &[f.clone()]));
		f.brightness = 0.5;
		assert!((effective_opacity(&it, &[f.clone()]) - 0.4).abs() < 1e-6);
		f.enabled = false;
		assert!(!item_enabled(&it, &[f]));
		assert!(item_enabled(&item(2, None, 0), &[]));
	}

	fn orders(items: &[RoomItem], g: Option<u32>) -> Vec<u32> {
		items_in(items, g).iter().map(|i| i.id).collect()
	}

	#[test]
	fn move_to_folder_appends_and_validates() {
		let folders = vec![Folder::new(1, "a", 0)];
		let mut items = vec![item(1, None, 0), item(2, Some(1), 0), item(3, None, 1)];
		assert!(move_item_to_folder(&mut items, &folders, 1, Some(1)));
		assert_eq!(orders(&items, Some(1)), vec![2, 1]);
		assert!(!move_item_to_folder(&mut items, &folders, 3, Some(7)));
		assert_eq!(items[2].folder, None);
		assert!(!move_item_to_folder(&mut items, &folders, 42, None));
		assert!(move_item_to_folder(&mut items, &folders, 2, None));
		assert_eq!(orders(&items, None), vec![3, 2]);
	}

	#[test]
	fn move_up_down_inside_group() {
		let mut items = vec![item(1, None, 0), item(2, None, 1), item(3, None, 2), item(4, Some(1), 0)];
		assert!(move_item(&mut items, 3, -1));
		assert_eq!(orders(&items, None), vec![1, 3, 2]);
		assert!(!move_item(&mut items, 1, -1)); // already first
		assert!(!move_item(&mut items, 2, 1)); // already last
		assert!(move_item(&mut items, 1, 1));
		assert_eq!(orders(&items, None), vec![3, 1, 2]);
		assert!(!move_item(&mut items, 4, 1)); // alone in its folder
		assert!(!move_item(&mut items, 99, 1));
	}

	#[test]
	fn move_works_with_equal_orders() {
		// old files: every order is 0 -> the list order counts
		let mut items = vec![item(1, None, 0), item(2, None, 0), item(3, None, 0)];
		assert!(move_item(&mut items, 3, -1));
		assert_eq!(orders(&items, None), vec![1, 3, 2]);
	}

	#[test]
	fn move_folder_among_folders() {
		let mut fs = vec![Folder::new(1, "a", 0), Folder::new(2, "b", 1), Folder::new(3, "c", 2)];
		assert!(move_folder(&mut fs, 3, -1));
		let ids: Vec<u32> = folders_sorted(&fs).iter().map(|f| f.id).collect();
		assert_eq!(ids, vec![1, 3, 2]);
		assert!(!move_folder(&mut fs, 1, -1));
	}

	#[test]
	fn normalize_makes_dense_orders() {
		let mut items = vec![item(1, None, 5), item(2, None, 5), item(3, None, -3), item(4, Some(1), 9)];
		let mut fs = vec![Folder::new(1, "a", 7), Folder::new(2, "b", 7)];
		normalize_order(&mut items, &mut fs);
		assert_eq!(orders(&items, None), vec![3, 1, 2]);
		assert_eq!(items.iter().map(|i| i.order).collect::<Vec<_>>(), vec![1, 2, 0, 0]);
		assert_eq!(fs.iter().map(|f| f.order).collect::<Vec<_>>(), vec![0, 1]);
		// idempotent
		let before = items.iter().map(|i| i.order).collect::<Vec<_>>();
		normalize_order(&mut items, &mut fs);
		assert_eq!(items.iter().map(|i| i.order).collect::<Vec<_>>(), before);
	}

	#[test]
	fn delete_folder_releases_or_removes() {
		let mut items = vec![item(1, None, 0), item(2, Some(1), 0), item(3, Some(1), 1)];
		let mut fs = vec![Folder::new(1, "a", 0), Folder::new(2, "b", 1)];
		assert!(delete_folder(&mut items, &mut fs, 1, false).is_empty());
		assert_eq!(items.len(), 3);
		assert_eq!(orders(&items, None), vec![1, 2, 3]);
		assert_eq!(fs.len(), 1);
		assert_eq!(fs[0].order, 0);
		let mut items = vec![item(1, None, 0), item(2, Some(1), 0), item(3, Some(1), 1)];
		let mut fs = vec![Folder::new(1, "a", 0)];
		assert_eq!(delete_folder(&mut items, &mut fs, 1, true), vec![2, 3]);
		assert_eq!(items.len(), 1);
		assert!(fs.is_empty());
		assert!(delete_folder(&mut items, &mut fs, 5, true).is_empty());
		assert_eq!(items.len(), 1);
	}

	#[test]
	fn bulk_move_keeps_relative_order() {
		let fs = vec![Folder::new(1, "a", 0)];
		let mut items = vec![item(1, None, 0), item(2, None, 1), item(3, None, 2), item(4, Some(1), 0)];
		assert_eq!(move_items_to_folder(&mut items, &fs, &[3, 1, 77], Some(1)), 2);
		assert_eq!(orders(&items, Some(1)), vec![4, 1, 3]);
		assert_eq!(move_items_to_folder(&mut items, &fs, &[2], Some(9)), 0);
		assert_eq!(items[1].folder, None);
	}

	#[test]
	fn bulk_style_and_switch() {
		let mut items = vec![item(1, None, 0), item(2, None, 1), item(3, None, 2)];
		assert_eq!(set_style_many(&mut items, &[1, 3], Some(red())), 2);
		assert!(items[0].style.is_some() && items[1].style.is_none() && items[2].style.is_some());
		assert_eq!(set_style_many(&mut items, &[1], None), 1);
		assert!(items[0].style.is_none());
		assert_eq!(set_enabled_many(&mut items, &[2], false), 1);
		assert!(!items[1].enabled);
		assert_eq!(existing_ids(&items, &[3, 50]), vec![3]);
	}

	#[test]
	fn old_json_loads() {
		// a room.json written before styles / folders existed: today's file with the new keys removed
		let mut now = crate::room::RoomData::default();
		now.items.push(item(1, None, 0));
		let mut v = serde_json::to_value(&now).unwrap();
		v.as_object_mut().unwrap().remove("folders");
		v.as_object_mut().unwrap().remove("next_folder_id");
		for it in v["items"].as_array_mut().unwrap() {
			for k in ["style", "folder", "order"] {
				it.as_object_mut().unwrap().remove(k);
			}
		}
		let old = v.to_string();
		let d: crate::room::RoomData = serde_json::from_str(&old).expect("old room.json must load");
		assert_eq!(d.items.len(), 1);
		assert!(d.items[0].style.is_none() && d.items[0].folder.is_none() && d.items[0].order == 0);
		assert!(d.folders.is_empty());
		assert_eq!(d.next_folder_id, 1);
	}

	#[test]
	fn new_json_round_trips() {
		let mut d = crate::room::RoomData::default();
		d.folders.push(Folder { style: Some(red()), ..Folder::new(1, "f", 0) });
		d.items.push(RoomItem { style: Some(Style::default()), ..item(1, Some(1), 3) });
		let t = serde_json::to_string(&d).unwrap();
		let back: crate::room::RoomData = serde_json::from_str(&t).unwrap();
		assert_eq!(back.folders, d.folders);
		assert_eq!(back.items[0].folder, Some(1));
		assert_eq!(back.items[0].order, 3);
	}
}
