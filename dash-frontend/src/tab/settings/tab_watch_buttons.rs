//! "Кнопки годинника": which buttons the watch shows and in what order.
//! The list itself comes from `wlx_common::watch_buttons` (built-in buttons + the user's own).

use std::{cell::RefCell, rc::Rc, sync::Arc};

use wgui::{
	components::button::ComponentButton,
	layout::WidgetID,
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::{
	config::GeneralConfig,
	config_io,
	dash_interface::ConfigChangeKind,
	watch_buttons::{GRID_COLUMNS, builtin_look, grid, is_shown, keep_cells, move_to_cell, plugins_dir},
};

use crate::{
	tab::settings::macros::{MacroParams, options_category_text},
	views::ViewUpdateParams,
};

#[derive(Clone, Debug)]
enum Task {
	/// tap on a tile: pick it (it waits for a tap on the cell to go to)
	Pick(String),
	/// put the button into this cell of the grid (a button already there swaps with it)
	MoveTo(String, usize),
	/// second tap on the picked tile: show or hide it
	Toggle(String),
	/// «Зберегти»: save now and remember this layout as «mine»
	SaveMine,
	/// back to «mine» (or to the standard layout when nothing is remembered)
	ResetDefaults,
}

/// The button that was tapped and waits for its new cell
#[derive(Default)]
struct Pick {
	picked: Option<String>,
}

/// The user's own default layout («Запам'ятати як моє»)
#[derive(serde::Serialize, serde::Deserialize)]
struct Mine {
	order: Vec<Arc<str>>,
	hidden: Vec<Arc<str>>,
}

fn mine_path() -> std::path::PathBuf {
	config_io::get_config_root().join("watch-buttons-mine.json")
}

fn load_mine() -> Option<Mine> {
	serde_json::from_str(&std::fs::read_to_string(mine_path()).ok()?).ok()
}

pub struct State {
	tasks: Tasks<Task>,
	list_id: WidgetID,
	/// the hidden buttons, under the grid (on the watch they take no cell)
	hidden_id: WidgetID,
	pick: Rc<RefCell<Pick>>,
}

fn add_button(mp: &mut MacroParams, parent: WidgetID, text: &str, tooltip: &str, icon: &str, tasks: &Tasks<Task>, task: Task) -> anyhow::Result<()> {
	let id = format!("{}", mp.idx);
	mp.idx += 1;
	let mut params = TemplateParams::new();
	params.insert("id", &id);
	params.insert("text", text);
	params.insert("tooltip", tooltip);
	params.insert("icon", icon);
	mp.parser_state
		.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, parent, params)?;
	mp.parser_state
		.fetch_component_as::<ComponentButton>(&id)?
		.on_click(Rc::new({
			let tasks = tasks.clone();
			move |_common, _e| {
				tasks.push(task.clone());
				Ok(())
			}
		}));
	Ok(())
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Кнопки годинника", "@/dashboard/controller.svg")?;

		let mut params = TemplateParams::new();
		params.insert_str(
			"text",
			format!(
				"Сітка тут — точно як на годиннику. Перемістити: торкнись кнопки (вона засвітиться), потім будь-якої клітинки, навіть порожньої; кожна кнопка тримає своє місце. Сховати: торкнись кнопки двічі — вона піде в ряд «Сховані» під сіткою. Показати: торкнись схованої, потім клітинки (або двічі — на її старе місце). Свої кнопки (інші програми теж) — файли .json у {}",
				plugins_dir().display()
			),
		);
		mp
			.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, params)?;

		let tasks = Tasks::<Task>::new();
		add_button(
			mp,
			c,
			"Зберегти",
			"Зберегти це розташування зараз; «Як за замовчуванням» повертатиме саме його",
			"@/dashboard/check.svg",
			&tasks,
			Task::SaveMine,
		)?;
		add_button(
			mp,
			c,
			"Як за замовчуванням",
			"Повернути запам'ятоване «моє» розташування (а якщо нічого не запам'ятовано — стандартне)",
			"@/dashboard/back.svg",
			&tasks,
			Task::ResetDefaults,
		)?;

		// the watch in miniature: the tiles are laid out exactly as on the wrist
		let preview_id = format!("{}", mp.idx);
		mp.idx += 1;
		let mut params = TemplateParams::new();
		params.insert("id", &preview_id);
		mp.parser_state
			.instantiate_template(mp.doc_params, "WatchPreview", mp.layout, c, params)?;
		let list_id = mp.parser_state.get_widget_id(&format!("{preview_id}_grid"))?;
		let hidden_id = mp.parser_state.get_widget_id(&format!("{preview_id}_hidden"))?;

		let pick = Rc::new(RefCell::new(Pick::default()));
		fill_list(
			mp.layout,
			mp.parser_state,
			mp.doc_params,
			mp.config,
			(list_id, hidden_id),
			&tasks,
			&pick,
		)?;

		Ok(State { tasks, list_id, hidden_id, pick })
	}

	pub fn update(
		&mut self,
		par: &mut ViewUpdateParams,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		let mut changed = false;
		let mut config_changed = false;
		for task in self.tasks.drain() {
			let config = &mut *par.general_config;
			log::info!("watch buttons: {task:?}");
			match task {
				Task::Pick(id) => {
					self.pick.borrow_mut().picked = Some(id);
					changed = true;
					continue;
				}
				Task::MoveTo(id, cell) => {
					move_to_cell(config, &id, cell);
					// a hidden button put into a cell is shown again
					config.watch_buttons_hidden.retain(|h| **h != *id);
				}
				Task::SaveMine => {
					let mine = Mine {
						order: grid(config)
							.into_iter()
							.map(|c| c.map_or_else(|| Arc::from(""), |b| Arc::from(b.id)))
							.collect(),
						hidden: config.watch_buttons_hidden.clone(),
					};
					if let Ok(text) = serde_json::to_string_pretty(&mine) {
						let _ = std::fs::write(mine_path(), text);
					}
					// the settings are written to disk too (on any change WayVR saves them at once)
				}
				Task::ResetDefaults => match load_mine() {
					Some(mine) => {
						config.watch_buttons_order = mine.order;
						config.watch_buttons_hidden = mine.hidden;
					}
					None => {
						config.watch_buttons_order.clear();
						config.watch_buttons_hidden.clear();
					}
				},
				Task::Toggle(id) => {
					keep_cells(config);
					let shown = is_shown(config, &id);
					config.watch_buttons_hidden.retain(|h| **h != *id);
					if shown {
						config.watch_buttons_hidden.push(id.into());
					}
				}
			}
			self.pick.borrow_mut().picked = None;
			changed = true;
			config_changed = true;
		}

		if changed {
			par.layout.remove_children(self.list_id);
			par.layout.remove_children(self.hidden_id);
			fill_list(
				par.layout,
				parser_state,
				doc_params,
				par.general_config,
				(self.list_id, self.hidden_id),
				&self.tasks,
				&self.pick,
			)?;
			if config_changed {
				par.config_change_kind.replace(ConfigChangeKind::OverlayConfig);
			}
		}
		Ok(())
	}
}

fn fill_list(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	config: &GeneralConfig,
	(list_id, hidden_id): (WidgetID, WidgetID),
	tasks: &Tasks<Task>,
	pick: &Rc<RefCell<Pick>>,
) -> anyhow::Result<()> {
	let picked = pick.borrow().picked.clone();

	let mut grid = grid(config);
	let total = grid.iter().flatten().count();
	// a fixed size: every button fits, with one spare row; it does not grow when a button
	// goes into the last row
	let rows = grid.len().div_ceil(GRID_COLUMNS).max(total.div_ceil(GRID_COLUMNS) + 1);
	grid.resize(rows * GRID_COLUMNS, None);

	// the grid looks exactly as the watch: a hidden button leaves its cell empty there,
	// so here it is listed under the grid instead
	let mut hidden = Vec::new();
	let mut slots = Vec::with_capacity(grid.len());
	for (cell, slot) in grid.into_iter().enumerate() {
		match slot {
			Some(b) if !is_shown(config, &b.id) => {
				hidden.push((cell, b));
				slots.push((cell, None, list_id));
			}
			other => slots.push((cell, other, list_id)),
		}
	}
	slots.extend(hidden.into_iter().map(|(cell, b)| (cell, Some(b), hidden_id)));

	for (cell, slot, parent) in slots {
		let id = if parent == hidden_id { format!("watch_hidden_{cell}") } else { format!("watch_cell_{cell}") };
		let list_id = parent;
		let mut params = TemplateParams::new();
		params.insert("id", &id);

		let Some(button) = slot else {
			// an empty cell: the picked button goes here
			parser_state.instantiate_template(doc_params, "WatchTileEmpty", layout, list_id, params)?;
			parser_state
				.fetch_component_as::<ComponentButton>(&id)?
				.on_click(Rc::new({
					let tasks = tasks.clone();
					let picked = picked.clone();
					move |_common, _e| {
						if let Some(p) = &picked {
							tasks.push(Task::MoveTo(p.clone(), cell));
						}
						Ok(())
					}
				}));
			continue;
		};

		let shown = is_shown(config, &button.id);
		let is_picked = picked.as_deref() == Some(button.id.as_str());
		params.insert("tooltip", &button.title);
		// a hidden button is drawn dim, the picked one is lit
		params.insert(
			"color",
			if is_picked {
				"primary"
			} else if shown {
				"background_contrast"
			} else {
				"background_contrast(transparent)"
			},
		);
		params.insert("border", if is_picked { "on_background" } else if shown { "primary" } else { "outline" });
		params.insert(
			"status",
			if is_picked {
				"▶ вибрано"
			} else if shown {
				"● показується"
			} else {
				"○ сховано"
			},
		);
		params.insert(
			"status_color",
			if is_picked { "on_background" } else if shown { "primary" } else { "on_background_variant" },
		);

		let template = if let Some((icon, text)) = builtin_look(&button.id) {
			params.insert("icon", icon);
			params.insert("text", text);
			"WatchTile"
		} else if let Some(plugin) = &button.plugin {
			params.insert("text", &plugin.name);
			match plugin.icon_path().filter(|p| p.is_file()) {
				Some(icon) => {
					params.insert_str("icon", icon.to_string_lossy().to_string());
					"WatchTileFile"
				}
				None => "WatchTileText",
			}
		} else {
			params.insert("text", &button.title);
			"WatchTileText"
		};
		parser_state.instantiate_template(doc_params, template, layout, list_id, params)?;

		let bid = button.id.clone();
		let in_tray = parent == hidden_id;
		parser_state
			.fetch_component_as::<ComponentButton>(&id)?
			.on_click(Rc::new({
				let tasks = tasks.clone();
				let picked = picked.clone();
				move |_common, _e| {
					match &picked {
						Some(p) if *p == bid => tasks.push(Task::Toggle(bid.clone())),
						// in the hidden row a tap only picks (the button keeps no cell there)
						Some(p) if !in_tray => tasks.push(Task::MoveTo(p.clone(), cell)),
						_ => tasks.push(Task::Pick(bid.clone())),
					}
					Ok(())
				}
			}));
	}
	Ok(())
}
