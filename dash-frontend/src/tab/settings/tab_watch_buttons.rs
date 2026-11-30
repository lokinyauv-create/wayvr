//! "Кнопки годинника": which buttons the watch shows and in what order.
//! The list itself comes from `wlx_common::watch_buttons` (built-in buttons + the user's own).

use std::{cell::RefCell, rc::Rc};

use wgui::{
	components::{ComponentTrait, button::ComponentButton},
	event::{CallbackMetadata, EventListenerKind, StyleSetRequest},
	taffy::{LengthPercentageAuto, Rect},
	layout::WidgetID,
	widget::EventResult,
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::{
	config::GeneralConfig,
	dash_interface::ConfigChangeKind,
	watch_buttons::{GRID_COLUMNS, builtin_look, grid, is_shown, move_to_cell, plugins_dir},
};

use crate::{
	tab::settings::macros::{MacroParams, options_category_text},
	views::ViewUpdateParams,
};

#[derive(Clone)]
enum Task {
	/// put the button into this cell of the grid (a button already there swaps with it)
	MoveTo(String, usize),
	/// tap on a tile: show or hide it
	Toggle(String),
	ResetDefaults,
}

/// Which tile is being dragged and which cell the pointer is over
#[derive(Default)]
struct Drag {
	pressed: Option<(String, usize)>,
	hover: Option<usize>,
	/// pointer position at the press and the tile's place in the grid, to move the floating icon
	start_pointer: glam::Vec2,
	start_tile: glam::Vec2,
}

pub struct State {
	tasks: Tasks<Task>,
	list_id: WidgetID,
	drag: Rc<RefCell<Drag>>,
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Кнопки годинника", "@/dashboard/controller.svg")?;

		let mut params = TemplateParams::new();
		params.insert_str(
			"text",
			format!(
				"Торкнись плитки — показати або сховати (схована тьмяна). Затисни плитку і перетягни в будь-яку клітинку, навіть порожню: кожна кнопка тримає своє місце. Свої кнопки (інші програми теж) — файли .json у {}",
				plugins_dir().display()
			),
		);
		mp
			.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, params)?;

		let tasks = Tasks::<Task>::new();

		// back to the build's own order (all shown)
		let reset_id = format!("{}", mp.idx);
		mp.idx += 1;
		let mut params = TemplateParams::new();
		params.insert("id", &reset_id);
		params.insert("text", "Як за замовчуванням");
		params.insert("tooltip", "Повернути стандартний порядок і показати всі кнопки");
		params.insert("icon", "@/dashboard/back.svg");
		mp.parser_state
			.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, params)?;
		mp.parser_state
			.fetch_component_as::<ComponentButton>(&reset_id)?
			.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_common, _e| {
					tasks.push(Task::ResetDefaults);
					Ok(())
				}
			}));

		// the watch in miniature: the tiles are laid out exactly as on the wrist
		let preview_id = format!("{}", mp.idx);
		mp.idx += 1;
		let mut params = TemplateParams::new();
		params.insert("id", &preview_id);
		mp.parser_state
			.instantiate_template(mp.doc_params, "WatchPreview", mp.layout, c, params)?;
		let list_id = mp.parser_state.get_widget_id(&format!("{preview_id}_grid"))?;

		let drag = Rc::new(RefCell::new(Drag::default()));
		fill_list(
			mp.layout,
			mp.parser_state,
			mp.doc_params,
			mp.config,
			list_id,
			&tasks,
			&drag,
		)?;

		Ok(State { tasks, list_id, drag })
	}

	pub fn update(
		&mut self,
		par: &mut ViewUpdateParams,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		let mut changed = false;
		for task in self.tasks.drain() {
			let config = &mut *par.general_config;
			match task {
				Task::MoveTo(id, cell) => move_to_cell(config, &id, cell),
				Task::ResetDefaults => {
					config.watch_buttons_order.clear();
					config.watch_buttons_hidden.clear();
				}
				Task::Toggle(id) => {
					let shown = is_shown(config, &id);
					config.watch_buttons_hidden.retain(|h| **h != *id);
					if shown {
						config.watch_buttons_hidden.push(id.into());
					}
				}
			}
			changed = true;
		}

		if changed {
			par.layout.remove_children(self.list_id);
			fill_list(
				par.layout,
				parser_state,
				doc_params,
				par.general_config,
				self.list_id,
				&self.tasks,
				&self.drag,
			)?;
			par.config_change_kind.replace(ConfigChangeKind::OverlayConfig);
		}
		Ok(())
	}
}

fn fill_list(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	config: &GeneralConfig,
	list_id: WidgetID,
	tasks: &Tasks<Task>,
	drag: &Rc<RefCell<Drag>>,
) -> anyhow::Result<()> {
	*drag.borrow_mut() = Drag::default();

	let mut floats: Vec<(String, &str, TemplateParams)> = Vec::new();
	let mut items: Vec<(String, String)> = Vec::new(); // (button id, tile element id)
	// (cell, element id) of every cell, empty ones included: all of them are drop targets
	let mut cells: Vec<(usize, String)> = Vec::new();

	let mut grid = grid(config);
	// one more empty row, so a button can go below the others too
	let rows = grid.len().div_ceil(GRID_COLUMNS) + 1;
	grid.resize(rows * GRID_COLUMNS, None);

	for (cell, slot) in grid.into_iter().enumerate() {
		let Some(button) = slot else {
			let id = format!("watch_empty_{cell}");
			let mut params = TemplateParams::new();
			params.insert("id", &id);
			parser_state.instantiate_template(doc_params, "WatchTileEmpty", layout, list_id, params)?;
			cells.push((cell, id));
			continue;
		};
		let i = items.len();
		let id = format!("watch_btn_{i}");
		cells.push((cell, id.clone()));
		let shown = is_shown(config, &button.id);

		let mut params = TemplateParams::new();
		params.insert("id", &id);
		params.insert("tooltip", &button.title);
		// a hidden button is drawn dim
		params.insert(
			"color",
			if shown { "background_contrast" } else { "background_contrast(transparent)" },
		);

		params.insert("border", if shown { "primary" } else { "outline" });
		params.insert("status", if shown { "● показується" } else { "○ сховано" });
		params.insert("status_color", if shown { "primary" } else { "on_background_variant" });

		// the floating icon of this tile is created now and shown while it is dragged
		let mut fparams = TemplateParams::new();
		let fid = format!("watch_float_{i}");
		fparams.insert("id", &fid);

		let (template, float_template) = if let Some((icon, text)) = builtin_look(&button.id) {
			params.insert("icon", icon);
			params.insert("text", text);
			fparams.insert("icon", icon);
			("WatchTile", "WatchFloat")
		} else if let Some(plugin) = &button.plugin {
			params.insert("text", &plugin.name);
			fparams.insert("text", &plugin.name);
			match plugin.icon_path().filter(|p| p.is_file()) {
				Some(icon) => {
					params.insert_str("icon", icon.to_string_lossy().to_string());
					fparams.insert_str("icon", icon.to_string_lossy().to_string());
					("WatchTileFile", "WatchFloatFile")
				}
				None => ("WatchTileText", "WatchFloatText"),
			}
		} else {
			params.insert("text", &button.title);
			fparams.insert("text", &button.title);
			("WatchTileText", "WatchFloatText")
		};
		parser_state.instantiate_template(doc_params, template, layout, list_id, params)?;
		floats.push((fid, float_template, fparams));
		items.push((button.id.clone(), id));
	}

	// the floating icons come after the tiles, so they are drawn on top
	for (fid, template, fparams) in floats.iter_mut() {
		let params = std::mem::replace(fparams, TemplateParams::new());
		parser_state.instantiate_template(doc_params, template, layout, list_id, params)?;
		let _ = fid;
	}

	// which cell the pointer is over (the drop target)
	for (cell, id) in &cells {
		// a button tile is a component: its widget is the button's own one
		let widget_id = match parser_state.fetch_component_as::<ComponentButton>(id) {
			Ok(button) => button.base().get_id(),
			Err(_) => parser_state.get_widget_id(id)?,
		};
		let cell = *cell;
		layout.add_event_listener::<(), ()>(
			widget_id,
			EventListenerKind::MouseEnter,
			Box::new({
				let drag = drag.clone();
				move |_c, _d, (), ()| {
					drag.borrow_mut().hover = Some(cell);
					Ok(EventResult::Pass)
				}
			}),
		);
		layout.add_event_listener::<(), ()>(
			widget_id,
			EventListenerKind::MouseLeave,
			Box::new({
				let drag = drag.clone();
				move |_c, _d, (), ()| {
					let mut drag = drag.borrow_mut();
					if drag.hover == Some(cell) {
						drag.hover = None;
					}
					Ok(EventResult::Pass)
				}
			}),
		);
	}
	let cell_of: std::collections::HashMap<String, usize> =
		cells.iter().map(|(c, id)| (id.clone(), *c)).collect();

	for (i, (bid, id)) in items.into_iter().enumerate() {
		let component = parser_state.fetch_component_as::<ComponentButton>(&id)?;
		let widget_id = component.base().get_id();
		let float_id = parser_state.get_widget_id(&format!("watch_float_{i}"))?;

		let cell = cell_of[&id];
		layout.add_event_listener::<(), ()>(
			widget_id,
			EventListenerKind::MousePress,
			Box::new({
				let drag = drag.clone();
				let bid = bid.clone();
				move |common, data, (), ()| {
					let mut drag = drag.borrow_mut();
					drag.pressed = Some((bid.clone(), cell));
					drag.hover = Some(cell);
					if let CallbackMetadata::MouseButton(e) = &data.metadata {
						drag.start_pointer = e.pos;
					}
					drag.start_tile = common.state.get_node_boundary(data.node_id).pos;
					common.alterables.set_widget_visible(float_id, true);
					common.alterables.set_style(float_id, float_margin(drag.start_tile + glam::vec2(26.0, 20.0)));
					common.alterables.mark_redraw();
					// no swipe-scrolling of the page while a tile is held
					Ok(EventResult::ConsumedExclusive)
				}
			}),
		);
		// the floating icon follows the pointer
		layout.add_event_listener::<(), ()>(
			widget_id,
			EventListenerKind::MouseMotion,
			Box::new({
				let drag = drag.clone();
				move |common, data, (), ()| {
					let drag = drag.borrow();
					if drag.pressed.is_none() {
						return Ok(EventResult::Pass);
					}
					if let CallbackMetadata::MousePosition(m) = &data.metadata {
						let at = drag.start_tile + (m.pos - drag.start_pointer) + glam::vec2(26.0, 20.0);
						common.alterables.set_style(float_id, float_margin(at));
						common.alterables.mark_redraw();
					}
					Ok(EventResult::Pass)
				}
			}),
		);
		// the release comes to the tile that was pressed: where the pointer is now decides
		// between a tap (same tile: show/hide) and a drop (another tile: move there)
		layout.add_event_listener::<(), ()>(
			widget_id,
			EventListenerKind::MouseRelease,
			Box::new({
				let drag = drag.clone();
				let tasks = tasks.clone();
				move |common, _d, (), ()| {
					let mut drag = drag.borrow_mut();
					let Some((from, from_cell)) = drag.pressed.take() else {
						return Ok(EventResult::Pass);
					};
					common.alterables.set_widget_visible(float_id, false);
					match drag.hover.take() {
						Some(to) if to != from_cell => tasks.push(Task::MoveTo(from, to)),
						_ => tasks.push(Task::Toggle(from)),
					}
					Ok(EventResult::Pass)
				}
			}),
		);
	}
	Ok(())
}

/// Where the floating icon sits: its offset inside the grid (it is positioned absolutely)
fn float_margin(at: glam::Vec2) -> StyleSetRequest {
	StyleSetRequest::Margin(Rect {
		left: LengthPercentageAuto::length(at.x - 26.0),
		right: LengthPercentageAuto::length(0.0),
		top: LengthPercentageAuto::length(at.y - 26.0),
		bottom: LengthPercentageAuto::length(0.0),
	})
}
