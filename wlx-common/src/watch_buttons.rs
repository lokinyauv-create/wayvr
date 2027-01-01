//! Buttons on the watch: the built-in ones and the user's own ones ("plugins"),
//! one JSON file each in `~/.config/wayvr/watch-buttons/`. Another program can add
//! a button just by dropping such a file there. Example `discord-mute.json`:
//!
//! ```json
//! {
//!   "name": "Discord",
//!   "tooltip": "Вимкнути мікрофон у Discord",
//!   "icon": "discord-mute.svg",
//!   "press": "./discord-mute.sh toggle",
//!   "active": "./discord-mute.sh is-muted"
//! }
//! ```
//!
//! `press` runs on a click, `active` is polled every `interval_ms`: exit code 0 lights the
//! button up. Both run with `sh -c` inside the `watch-buttons` folder. `icon` is an SVG file
//! (relative to that folder or absolute); without it the button shows only its name.
//!
//! Which buttons are shown and in what order lives in `GeneralConfig::watch_buttons_order`
//! and `GeneralConfig::watch_buttons_hidden`; the dashboard edits them.

use std::{path::PathBuf, sync::Arc};

use serde::Deserialize;

use crate::{config::GeneralConfig, config_io};

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WatchPlugin {
	/// short text under the icon
	pub name: String,
	#[serde(default)]
	pub tooltip: Option<String>,
	#[serde(default)]
	pub icon: Option<String>,
	pub press: String,
	#[serde(default)]
	pub active: Option<String>,
	#[serde(default = "def_interval")]
	pub interval_ms: u64,
}

const fn def_interval() -> u64 {
	1000
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchButton {
	/// `center`, `keyboard`, ... for built-in buttons, `plugin:<file name>` for the user's own
	pub id: String,
	/// name for the dashboard list
	pub title: String,
	pub plugin: Option<WatchPlugin>,
}

/// Built-in buttons in their default order: id and the name shown in the dashboard
pub const BUILTIN: &[(&str, &str)] = &[
	("dashboard", "Параметри (ця панель)"),
	("edit", "Редагування вікон"),
	("center", "Центрувати (монітори й клавіатуру туди, куди дивишся)"),
	("keyboard", "Клавіатура"),
	("trackers", "Калібрування трекерів"),
	("stridewalk", "Ходьба на місці (меню)"),
	("fix_floor", "Виправити підлогу (поклади контролер на підлогу)"),
	("recenter", "Я тут (скинути моє положення в цю точку; лише Monado)"),
	("room", "Кімната: показати / сховати стіни й меблі"),
	("hand_frame", "Рамка: зробити фото, переклад чи QR-код руками"),
	("desk_prev", "◀ Попередня стільниця"),
	("desk_next", "Наступна стільниця ▶"),
];

/// Icon of a built-in button as a dashboard asset, and its short name (as on the watch)
pub fn builtin_look(id: &str) -> Option<(&'static str, &'static str)> {
	Some(match id {
		"dashboard" => ("@/dashboard/wayvr_dashboard_mono.svg", "Параметри"),
		"edit" => ("@/dashboard/watch_edit.svg", "Редагувати"),
		"center" => ("@/dashboard/watch_center.svg", "Центрувати"),
		"keyboard" => ("@/dashboard/watch_keyboard.svg", "Клавіатура"),
		"trackers" => ("@/dashboard/watch_track.svg", "Трекери"),
		"stridewalk" => ("@/dashboard/watch_walk.svg", "Ходьба"),
		"fix_floor" => ("@/dashboard/watch_fix-floor.svg", "Підлога"),
		"recenter" => ("@/dashboard/watch_recenter.svg", "Я тут"),
		"room" => ("@/dashboard/watch_room.svg", "Кімната"),
		"hand_frame" => ("@/dashboard/watch_frame.svg", "Рамка"),
		"desk_prev" => ("@/dashboard/arrow_left.svg", "Стіл ◀"),
		"desk_next" => ("@/dashboard/arrow_right.svg", "Стіл ▶"),
		_ => return None,
	})
}

pub const PLUGIN_PREFIX: &str = "plugin:";

pub fn plugins_dir() -> PathBuf {
	config_io::get_config_root().join("watch-buttons")
}

impl WatchPlugin {
	/// Absolute path of the icon file, if it has one
	pub fn icon_path(&self) -> Option<PathBuf> {
		let icon = self.icon.as_deref().filter(|i| !i.is_empty())?;
		Some(plugins_dir().join(icon))
	}
}

/// The user's own buttons, sorted by file name
pub fn load_plugins() -> Vec<(String, WatchPlugin)> {
	let Ok(entries) = std::fs::read_dir(plugins_dir()) else {
		return Vec::new();
	};

	let mut plugins: Vec<(String, WatchPlugin)> = entries
		.filter_map(Result::ok)
		.filter_map(|entry| {
			let path = entry.path();
			if !path.extension()?.to_str()?.eq_ignore_ascii_case("json") {
				return None;
			}
			let stem = path.file_stem()?.to_str()?.to_owned();
			let text = std::fs::read_to_string(&path).ok()?;
			// a button file always has a "press" command; other JSON files here (settings, tokens of
			// a button's script) are not buttons and are skipped without a warning
			let is_button = serde_json::from_str::<serde_json::Value>(&text)
				.ok()
				.is_some_and(|v| v.get("press").is_some());
			if !is_button {
				log::debug!("Not a watch button: {}", path.display());
				return None;
			}
			match serde_json::from_str::<WatchPlugin>(&text) {
				Ok(plugin) => Some((format!("{PLUGIN_PREFIX}{stem}"), plugin)),
				Err(e) => {
					log::warn!("Watch button {}: {e}", path.display());
					None
				}
			}
		})
		.collect();

	plugins.sort_by(|a, b| a.0.cmp(&b.0));
	plugins
}

/// Columns of the button grid on the watch (and in its miniature in the dashboard)
pub const GRID_COLUMNS: usize = 4;

/// The button grid, cell by cell (row after row, `GRID_COLUMNS` wide). `watch_buttons_order`
/// lists the cells: "" is an empty cell, and the id of a button that is gone now (a plugin
/// file removed for a while) keeps its cell empty, so the button gets it back when it returns.
/// Buttons not placed yet (see `cells`) follow in the default order.
pub fn grid(config: &GeneralConfig) -> Vec<Option<WatchButton>> {
	let mut rest = default_buttons();
	cells(config, &rest)
		.iter()
		.map(|id| rest.iter().position(|b| *b.id == **id).map(|pos| rest.remove(pos)))
		.collect()
}

/// `watch_buttons_order` together with the buttons that have no cell yet (`all` = every button there
/// is). Those go right behind the last button that is shown: no empty rows on the watch, and a gap left
/// on purpose stays. What was in such a cell (nothing that can be seen) moves to the next empty one.
fn cells(config: &GeneralConfig, all: &[WatchButton]) -> Vec<Arc<str>> {
	let mut ids = config.watch_buttons_order.clone();
	let behind = ids
		.iter()
		.rposition(|id| is_shown(config, id) && all.iter().any(|b| *b.id == **id))
		.map_or(0, |last| last + 1);
	let new: Vec<_> = all.iter().filter(|b| !ids.iter().any(|id| **id == *b.id)).collect();
	for (cell, button) in (behind..).zip(new) {
		let empty = (cell..ids.len()).find(|i| ids[*i].is_empty()).unwrap_or_else(|| {
			ids.push("".into());
			ids.len() - 1
		});
		ids.swap(cell, empty);
		ids[cell] = button.id.as_str().into();
	}
	ids
}

/// Writes down the cells of the buttons that are new, so that hiding another button does not move them
pub fn keep_cells(config: &mut GeneralConfig) {
	config.watch_buttons_order = cells(config, &default_buttons());
}

/// The cells the watch shows: a hidden button leaves its cell empty, empty cells at the end
/// are dropped
pub fn shown_grid(config: &GeneralConfig) -> Vec<Option<WatchButton>> {
	let mut cells: Vec<Option<WatchButton>> = grid(config)
		.into_iter()
		.map(|c| c.filter(|b| is_shown(config, &b.id)))
		.collect();
	while matches!(cells.last(), Some(None)) {
		cells.pop();
	}
	cells
}

/// Puts the button into the cell `cell`; a button already there takes the moved one's cell.
/// Nothing else moves.
pub fn move_to_cell(config: &mut GeneralConfig, id: &str, cell: usize) {
	let mut ids = cells(config, &default_buttons());
	let Some(from) = ids.iter().position(|i| **i == *id) else {
		return;
	};
	if cell >= ids.len() {
		ids.resize(cell + 1, "".into());
	}
	ids.swap(from, cell);
	while ids.last().is_some_and(|i| i.is_empty()) {
		ids.pop();
	}
	config.watch_buttons_order = ids;
}

/// Every button there is, in the user's order (the grid without its empty cells)
pub fn all_buttons(config: &GeneralConfig) -> Vec<WatchButton> {
	grid(config).into_iter().flatten().collect()
}

/// Built-in buttons and then the user's own, in the default order
fn default_buttons() -> Vec<WatchButton> {
	BUILTIN
		.iter()
		.map(|(id, title)| WatchButton {
			id: (*id).to_string(),
			title: (*title).to_string(),
			plugin: None,
		})
		.chain(load_plugins().into_iter().map(|(id, plugin)| WatchButton {
			id,
			title: plugin.tooltip.clone().unwrap_or_else(|| plugin.name.clone()),
			plugin: Some(plugin),
		}))
		.collect()
}

pub fn is_shown(config: &GeneralConfig, id: &str) -> bool {
	!config.watch_buttons_hidden.iter().any(|h| &**h == id)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn defaults_are_lokinyas_setup() {
		let config: GeneralConfig = serde_json::from_str("{}").unwrap();
		assert_eq!(&*config.color_palette, "Lokinya");
		assert!((config.ui_round_multiplier - 1.1).abs() < 1e-6);
		let first: Vec<_> = all_buttons(&config).into_iter().take(5).map(|b| b.id).collect();
		assert_eq!(first, ["dashboard", "edit", "center", "keyboard", "trackers"]);
		assert!(wgui::palette::PALETTES.iter().any(|(name, _)| *name == "Lokinya"));
	}

	fn ids(cells: &[Option<WatchButton>]) -> Vec<&str> {
		cells.iter().map(|c| c.as_ref().map_or("", |b| b.id.as_str())).collect()
	}

	#[test]
	fn cells_keep_their_place() {
		let mut config: GeneralConfig = serde_json::from_str("{}").unwrap();
		// into an empty cell far away: the cells between stay empty, nothing else moves
		let far = grid(&config).len() + 3;
		move_to_cell(&mut config, "center", far);
		let g = grid(&config);
		assert_eq!(&ids(&g)[..4], ["dashboard", "edit", "", "keyboard"]);
		assert_eq!(ids(&g)[far], "center");
		assert_eq!(ids(&g)[far - 1], "");
		// onto another button: the two swap
		move_to_cell(&mut config, "keyboard", 0);
		assert_eq!(&ids(&grid(&config))[..4], ["keyboard", "edit", "", "dashboard"]);
		// a hidden button leaves a hole on the watch, the empty end is dropped
		config.watch_buttons_hidden.push("edit".into());
		move_to_cell(&mut config, "center", 2);
		assert_eq!(&ids(&shown_grid(&config))[..4], ["keyboard", "", "center", "dashboard"]);
		// a button that is gone keeps its cell empty
		config.watch_buttons_order.insert(1, "plugin:gone".into());
		assert_eq!(ids(&grid(&config))[1], "");
	}

	#[test]
	fn a_new_button_makes_no_empty_rows() {
		let mut config: GeneralConfig = serde_json::from_str("{}").unwrap();
		let known: Vec<String> = all_buttons(&config).into_iter().map(|b| b.id).collect();
		// an order saved before «Рамка» was there: a gap, then hidden and gone buttons, an empty cell
		// between them, and a long tail
		config.watch_buttons_order = known
			.iter()
			.filter(|id| *id != "hand_frame" && *id != "room")
			.map(|id| id.as_str().into())
			.collect();
		config.watch_buttons_order.insert(1, "".into());
		let shown = config.watch_buttons_order.len();
		for id in ["plugin:gone", "", "room", "", ""] {
			config.watch_buttons_order.push(id.into());
		}
		config.watch_buttons_hidden.push("room".into());

		let g = grid(&config);
		assert_eq!(ids(&g)[1], "", "the gap is not filled");
		assert_eq!(&ids(&g)[shown..shown + 3], ["hand_frame", "", "room"]);
		assert_eq!(g.len(), shown + 5);
		assert_eq!(shown_grid(&config).len(), shown + 1);

		// hiding or moving another button does not send the new one somewhere else
		let last = known.last().unwrap().clone();
		keep_cells(&mut config);
		config.watch_buttons_hidden.push(last.as_str().into());
		assert_eq!(ids(&grid(&config))[shown], "hand_frame");
		move_to_cell(&mut config, "edit", 0);
		assert_eq!(ids(&grid(&config))[shown], "hand_frame");
		// the gone button has a cell of its own for the day it returns
		assert_eq!(&*config.watch_buttons_order[shown + 1], "plugin:gone");
	}
}
