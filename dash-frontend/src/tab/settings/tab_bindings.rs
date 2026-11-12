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

/// 0 = off, 1 = left, 2 = right, 3 = both
const HANDS: &[&str] = &["Вимкнено", "Ліва рука", "Права рука", "Обидві руки"];
const PRESSES: &[&str] = &["1 натиск", "2 натиски (двічі)", "3 натиски (тричі)"];

#[derive(Clone, Copy, PartialEq)]
struct Binding {
	hand: usize,
	input: usize,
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
	let mut b = Binding { hand: 0, input: 0, presses: 0 };
	let Some(action) = profiles
		.iter()
		.find(|p| p["profile"] == PROFILE)
		.and_then(|p| p.get(key))
		.and_then(Value::as_object)
	else {
		return b;
	};
	let (mut left, mut right) = (false, false);
	for (side, flag) in [("left", &mut left), ("right", &mut right)] {
		if let Some(path) = action.get(side).and_then(first_path) {
			*flag = true;
			if let Some(i) = INPUTS.iter().position(|(_, suffix)| path.ends_with(suffix)) {
				b.input = i;
			}
		}
	}
	b.hand = match (left, right) {
		(true, true) => 3,
		(true, false) => 1,
		(false, true) => 2,
		_ => 0,
	};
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
	if b.hand != 0 {
		let suffix = INPUTS[b.input].1;
		if b.hand == 1 || b.hand == 3 {
			action.insert("left".into(), json!(format!("/user/hand/left/input/{suffix}")));
		}
		if b.hand == 2 || b.hand == 3 {
			action.insert("right".into(), json!(format!("/user/hand/right/input/{suffix}")));
		}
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
	CycleHand(usize),
	CycleInput(usize),
	CyclePresses(usize),
	Apply,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	bindings: Vec<Binding>,
	changed_since_apply: bool,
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
		let state = State { tasks, root_id, bindings, changed_since_apply: false };
		fill(mp.layout, mp.parser_state, mp.doc_params, &state)?;
		Ok(state)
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
				Task::CycleHand(i) => {
					self.bindings[i].hand = (self.bindings[i].hand + 1) % HANDS.len();
					write_binding(ACTIONS[i].0, self.bindings[i]);
					self.changed_since_apply = true;
				}
				Task::CycleInput(i) => {
					self.bindings[i].input = (self.bindings[i].input + 1) % INPUTS.len();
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
		if changed {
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
		"Для кожної дії: рука, кнопка і кількість натискань. Торкнись кнопки, щоб перемкнути на наступний варіант. Після змін натисни «Застосувати» (WayVR перезапуститься за секунду; гра не закривається).",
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
		let on = b.hand != 0;
		button(layout, parser_state, doc_params, row, &format!("bind_hand_{i}"), HANDS[b.hand], on, &state.tasks, Task::CycleHand(i))?;
		if on {
			button(layout, parser_state, doc_params, row, &format!("bind_input_{i}"), INPUTS[b.input].0, true, &state.tasks, Task::CycleInput(i))?;
			button(layout, parser_state, doc_params, row, &format!("bind_press_{i}"), PRESSES[b.presses], true, &state.tasks, Task::CyclePresses(i))?;
		}
	}

	button(
		layout, parser_state, doc_params, state.root_id, "bind_apply",
		if state.changed_since_apply { "Застосувати зміни (перезапустить WayVR)" } else { "Застосувати (перезапустить WayVR)" },
		state.changed_since_apply, &state.tasks, Task::Apply,
	)?;
	Ok(())
}
