//! "Керування": which controller button does what in WayVR, for the Valve Index controllers.
//! Pick the hand, the button (trackpad included) and how many presses — as in OVR Advanced Settings.
//! Written to `~/.config/wayvr/openxr_actions.json5` (read when WayVR starts: "Apply" restarts it).

use std::{path::PathBuf, process::Command, rc::Rc};

use serde_json::{Map, Value, json};
use wgui::{
	components::button::ComponentButton,
	layout::WidgetID,
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};

use crate::tab::settings::macros::{MacroParams, options_category_text};

const PROFILE: &str = "/interaction_profiles/valve/index_controller";

/// (action key in the file, title, hint)
const ACTIONS: &[(&str, &str)] = &[
	("space_drag", "Рух простору (затисни й рухай рукою)"),
	("space_reset", "Скинути простір на місце"),
	("space_gravity", "Гравітація простору (вмикнути / вимкнути)"),
	("fix_floor", "Виправити підлогу (поклади контролер на підлогу, є 5 секунд)"),
	("show_hide", "Показати / сховати екрани"),
	("toggle_dashboard", "Меню WayVR"),
	("snap_turn_left", "Повернути простір ліворуч"),
	("snap_turn_right", "Повернути простір праворуч"),
];

/// (name, path after /user/hand/<side>/input/)
const INPUTS: &[(&str, &str)] = &[
	("Трекпад: дотик", "trackpad/touch"),
	("Трекпад: натиск", "trackpad/force"),
	("A", "a/click"),
	("B", "b/click"),
	("Система", "system/click"),
	("Стік: натиск", "thumbstick/click"),
	("Стік: дотик", "thumbstick/touch"),
	("Тригер", "trigger/click"),
	("Грип", "squeeze/force"),
];

const PRESSES: &[&str] = &["Натиск: 1", "Натиск: 2 (двічі)", "Натиск: 3 (тричі)"];

/// What is assigned to an action: a button per hand (index into INPUTS) and how many presses
#[derive(Clone, Copy, PartialEq)]
struct Binding {
	left: Option<usize>,
	right: Option<usize>,
	presses: usize,
}

fn file_path() -> PathBuf {
	let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
	home.join(".config/wayvr/openxr_actions.json5")
}

fn load_file() -> Vec<Value> {
	std::fs::read_to_string(file_path())
		.ok()
		.and_then(|t| serde_json::from_str::<Vec<Value>>(&t).ok())
		.unwrap_or_default()
}

fn first_path(v: &Value) -> Option<&str> {
	match v {
		Value::String(s) => Some(s),
		Value::Array(a) => a.first().and_then(Value::as_str),
		_ => None,
	}
}

fn read_binding(profiles: &[Value], key: &str) -> Binding {
	let mut b = Binding { left: None, right: None, presses: 0 };
	let Some(action) = profiles
		.iter()
		.find(|p| p["profile"] == PROFILE)
		.and_then(|p| p.get(key))
		.and_then(Value::as_object)
	else {
		return b;
	};
	for (side, slot) in [("left", &mut b.left), ("right", &mut b.right)] {
		if let Some(path) = action.get(side).and_then(first_path) {
			*slot = INPUTS.iter().position(|(_, suffix)| path.ends_with(suffix));
		}
	}
	b.presses = if action.get("triple_click").and_then(Value::as_bool) == Some(true) {
		2
	} else if action.get("double_click").and_then(Value::as_bool) == Some(true) {
		1
	} else {
		0
	};
	b
}

fn write_binding(key: &str, b: Binding) {
	let mut profiles = load_file();
	let Some(profile) = profiles.iter_mut().find(|p| p["profile"] == PROFILE).and_then(Value::as_object_mut) else {
		return;
	};
	let mut action = Map::new();
	if let Some(i) = b.left {
		action.insert("left".into(), json!(format!("/user/hand/left/input/{}", INPUTS[i].1)));
	}
	if let Some(i) = b.right {
		action.insert("right".into(), json!(format!("/user/hand/right/input/{}", INPUTS[i].1)));
	}
	if b.left.is_some() || b.right.is_some() {
		match b.presses {
			1 => {
				action.insert("double_click".into(), json!(true));
			}
			2 => {
				action.insert("triple_click".into(), json!(true));
			}
			_ => {}
		}
	}
	profile.insert(key.into(), Value::Object(action));

	let path = file_path();
	let backup = path.with_extension("json5.bak-before-bindings");
	if !backup.exists() {
		let _ = std::fs::copy(&path, &backup);
	}
	match serde_json::to_string_pretty(&profiles) {
		Ok(text) => {
			if let Err(e) = std::fs::write(&path, text) {
				log::error!("Bindings: cannot write {}: {e}", path.display());
			}
		}
		Err(e) => log::error!("Bindings: {e}"),
	}
}

#[derive(Clone)]
enum Task {
	/// wait for a button press on a controller to assign it to this action
	Learn(usize),
	CancelLearn,
	Clear(usize, bool), // action, left hand?
	CyclePresses(usize),
	Apply,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	bindings: Vec<Binding>,
	changed_since_apply: bool,
	/// the action that waits for a button press
	learning: Option<usize>,
	start_request: bool,
	cancel_request: bool,
	redraw: bool,
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Керування", "@/dashboard/controller.svg")?;
		let root_id = {
			let (pair, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Column,
					gap: wgui::taffy::prelude::length(10.0_f32),
					..Default::default()
				},
			)?;
			pair.id
		};
		let profiles = load_file();
		let bindings = ACTIONS.iter().map(|(key, _)| read_binding(&profiles, key)).collect();
		let tasks = Tasks::<Task>::new();
		let state = State {
			tasks,
			root_id,
			bindings,
			changed_since_apply: false,
			learning: None,
			start_request: false,
			cancel_request: false,
			redraw: false,
		};
		fill(mp.layout, mp.parser_state, mp.doc_params, &state)?;
		Ok(state)
	}

	/// the dashboard asks the controllers for a button press (once)
	pub fn take_start_request(&mut self) -> bool {
		std::mem::take(&mut self.start_request)
	}

	pub fn take_cancel_request(&mut self) -> bool {
		std::mem::take(&mut self.cancel_request)
	}

	pub fn is_learning(&self) -> bool {
		self.learning.is_some()
	}

	/// A controller button was pressed: "<left|right>:<input>"
	pub fn on_learned(&mut self, pressed: &str) {
		let Some(action) = self.learning.take() else {
			return;
		};
		let Some((side, input)) = pressed.split_once(':') else {
			return;
		};
		let Some(idx) = INPUTS.iter().position(|(_, suffix)| *suffix == input) else {
			return;
		};
		let b = &mut self.bindings[action];
		if side == "left" {
			b.left = Some(idx);
		} else {
			b.right = Some(idx);
		}
		write_binding(ACTIONS[action].0, *b);
		self.changed_since_apply = true;
		self.redraw = true;
	}

	pub fn update(
		&mut self,
		layout: &mut wgui::layout::Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		let mut changed = false;
		for task in self.tasks.drain() {
			match task {
				Task::Learn(i) => {
					self.learning = Some(i);
					self.start_request = true;
				}
				Task::CancelLearn => {
					if self.learning.take().is_some() {
						self.cancel_request = true;
					}
				}
				Task::Clear(i, left) => {
					if left {
						self.bindings[i].left = None;
					} else {
						self.bindings[i].right = None;
					}
					write_binding(ACTIONS[i].0, self.bindings[i]);
					self.changed_since_apply = true;
				}
				Task::CyclePresses(i) => {
					self.bindings[i].presses = (self.bindings[i].presses + 1) % PRESSES.len();
					write_binding(ACTIONS[i].0, self.bindings[i]);
					self.changed_since_apply = true;
				}
				Task::Apply => {
					// WayVR reads the bindings when it starts; restart it, detached from its own service
					let _ = Command::new("systemd-run")
						.args(["--user", "--collect", "--no-block", "sh", "-c", "sleep 1; ~/.local/bin/vr-start wayvr-restart"])
						.spawn();
					self.changed_since_apply = false;
				}
			}
			changed = true;
		}
		if changed || std::mem::take(&mut self.redraw) {
			layout.remove_children(self.root_id);
			fill(layout, parser_state, doc_params, self)?;
		}
		Ok(())
	}
}

fn button(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	parent: WidgetID,
	id: &str,
	text: &str,
	lit: bool,
	tasks: &Tasks<Task>,
	task: Task,
) -> anyhow::Result<()> {
	let mut params = TemplateParams::new();
	params.insert("id", id);
	params.insert("text", text);
	params.insert("border", if lit { "primary" } else { "outline" });
	params.insert("color", if lit { "background_contrast" } else { "background_contrast(transparent)" });
	params.insert("text_color", if lit { "primary" } else { "on_background_variant" });
	parser_state.instantiate_template(doc_params, "ChoiceButton", layout, parent, params)?;
	parser_state.fetch_component_as::<ComponentButton>(id)?.on_click(Rc::new({
		let tasks = tasks.clone();
		move |_c, _e| {
			tasks.push(task.clone());
			Ok(())
		}
	}));
	Ok(())
}

fn fill(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	state: &State,
) -> anyhow::Result<()> {
	let mut hint = TemplateParams::new();
	hint.insert(
		"text",
		"Натисни «Призначити» біля дії, потім просто натисни потрібну кнопку або торкнись трекпада на контролері — вона запам'ятається для тієї руки. Кількість натисків перемикається торканням. Після змін натисни «Застосувати».",
	);
	parser_state.instantiate_template(doc_params, "HintText", layout, state.root_id, hint)?;

	for (i, (_, title)) in ACTIONS.iter().enumerate() {
		let b = state.bindings[i];
		let mut t = TemplateParams::new();
		t.insert("text", title);
		parser_state.instantiate_template(doc_params, "HintText", layout, state.root_id, t)?;

		let (pair, _) = layout.add_child(
			state.root_id,
			wgui::widget::div::WidgetDiv::create(),
			wgui::taffy::Style {
				flex_direction: wgui::taffy::FlexDirection::Row,
				flex_wrap: wgui::taffy::FlexWrap::Wrap,
				gap: wgui::taffy::prelude::length(6.0_f32),
				..Default::default()
			},
		)?;
		let row = pair.id;

		for (left, slot, side) in [(true, b.left, "Ліва"), (false, b.right, "Права")] {
			if let Some(input) = slot {
				button(
					layout, parser_state, doc_params, row,
					&format!("bind_{}_{i}", if left { "l" } else { "r" }),
					&format!("{side}: {}  ✕", INPUTS[input].0),
					true, &state.tasks, Task::Clear(i, left),
				)?;
			}
		}
		if b.left.is_some() || b.right.is_some() {
			button(layout, parser_state, doc_params, row, &format!("bind_press_{i}"), PRESSES[b.presses], true, &state.tasks, Task::CyclePresses(i))?;
		}
		if state.learning == Some(i) {
			button(
				layout, parser_state, doc_params, row, &format!("bind_learn_{i}"),
				"Натисни кнопку на контролері…  (скасувати)", true, &state.tasks, Task::CancelLearn,
			)?;
		} else {
			button(
				layout, parser_state, doc_params, row, &format!("bind_learn_{i}"),
				"Призначити кнопку", false, &state.tasks, Task::Learn(i),
			)?;
		}
	}

	button(
		layout, parser_state, doc_params, state.root_id, "bind_apply",
		if state.changed_since_apply { "Застосувати зміни (перезапустить WayVR)" } else { "Застосувати (перезапустить WayVR)" },
		state.changed_since_apply, &state.tasks, Task::Apply,
	)?;
	Ok(())
}
