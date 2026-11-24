//! "Контролери": which 3D controller model WayVR draws in VR, and on/off.
//! The choice is written to `~/.config/wayvr/controllers/selected.json`; WayVR notices the change
//! within a second (no restart). Models are folders in `~/.config/wayvr/controllers`.
//! Created with Claude (AI).

use std::rc::Rc;

use wgui::{
	components::button::ComponentButton,
	layout::WidgetID,
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::controller_models::{self as models, ModelEntry, Selection};

use crate::tab::settings::{
	SettingType,
	macros::{MacroParams, options_category_text, options_checkbox, options_slider_f32},
};

#[derive(Clone)]
enum Task {
	SetEnabled(bool),
	SetModel(String),
	Rescan,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	selection: Selection,
	entries: Vec<ModelEntry>,
	grab_labels: [WidgetID; 2],
	grab_shown: [String; 2],
}

/// "Ліва  ████░░│░░░  0.42  ● ТРИМАЄ": the bar is the squeeze, `│` the level where a grab starts
fn grab_text(hand: usize) -> String {
	const N: usize = 24;
	let (v, held) = wlx_common::grab_live::get(hand);
	let start = wlx_common::grab_live::start();
	let filled = (v.clamp(0.0, 1.0) * N as f32).round() as usize;
	let mark = (start.clamp(0.0, 1.0) * N as f32).round() as usize;
	let bar: String = (0..N)
		.map(|i| if i == mark { '│' } else if i < filled { '█' } else { '░' })
		.collect();
	format!(
		"{}  {bar}  дотик/значення {:.2}  СИЛА {}  вказівний {:.2}  {}",
		if hand == 0 { "Ліва " } else { "Права" },
		v,
		wlx_common::grab_live::force(hand).map_or("— (немає)".to_string(), |f| format!("{f:.2}")),
		wlx_common::grab_live::trigger(hand),
		if held { "● ТРИМАЄ" } else { "" }
	)
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Контролери", "@/dashboard/vr.svg")?;
		// how hard the grip has to be squeezed to grab an overlay (applies at once)
		options_slider_f32(mp, c, SettingType::GrabSensitivity, 0.15, 0.95, 0.05)?;
		options_slider_f32(mp, c, SettingType::GrabForce, 0.03, 0.4, 0.01)?;
		options_checkbox(mp, c, SettingType::GrabAntiSlip)?;
		options_checkbox(mp, c, SettingType::AutoCapital)?;
		options_checkbox(mp, c, SettingType::BlockOnClickOnly)?;
		options_checkbox(mp, c, SettingType::ScrollLeftStick)?;
		options_slider_f32(mp, c, SettingType::OverlaySmoothing, 0.0, 0.9, 0.1)?;
		options_slider_f32(mp, c, SettingType::VoiceSilence, 1.0, 6.0, 0.5)?;
		options_checkbox(mp, c, SettingType::HapticsEnabled)?;
		options_checkbox(mp, c, SettingType::EcoMode)?;
		options_slider_f32(mp, c, SettingType::HapticsStrength, 0.1, 1.0, 0.1)?;
		// live squeeze of both hands: shows at which squeeze the grab starts (and lights up when it does)
		let mut grab_labels = [WidgetID::default(); 2];
		for (i, id) in grab_labels.iter_mut().enumerate() {
			let label = wgui::widget::label::WidgetLabel::create(
				&mut mp.layout.state,
				wgui::widget::label::WidgetLabelParams {
					content: wgui::i18n::Translation::from_raw_text(&grab_text(i)),
					..Default::default()
				},
			);
			*id = mp.layout.add_child(c, label, Default::default())?.0.id;
		}
		let root_id = {
			let (pair, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Column,
					gap: wgui::taffy::prelude::length(8.0_f32),
					..Default::default()
				},
			)?;
			pair.id
		};
		let tasks = Tasks::<Task>::new();
		let selection = models::load_selection();
		let entries = models::list_models();
		fill(mp.layout, mp.parser_state, mp.doc_params, root_id, &tasks, &selection, &entries)?;
		Ok(State { tasks, root_id, selection, entries, grab_labels, grab_shown: Default::default() })
	}

	pub fn update(
		&mut self,
		layout: &mut wgui::layout::Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		// live squeeze bars
		for i in 0..2 {
			let text = grab_text(i);
			if self.grab_shown[i] != text {
				let held = wlx_common::grab_live::get(i).1;
				let mut common = layout.common();
				if let Ok(mut label) = common.state.widgets.cast_as::<wgui::widget::label::WidgetLabel>(self.grab_labels[i]) {
					label.set_text(&mut common, wgui::i18n::Translation::from_raw_text(&text));
					let color = if held {
						wgui::drawing::Color::new(0.2, 1.0, 0.3, 1.0)
					} else {
						wgui::drawing::Color::new(0.85, 0.85, 0.9, 1.0)
					};
					label.set_color(&mut common, wgui::color::WguiColor::Raw(color), true);
				}
				self.grab_shown[i] = text;
			}
		}
		let mut changed = false;
		for task in self.tasks.drain() {
			match task {
				Task::SetEnabled(on) => {
					self.selection.enabled = on;
					models::save_selection(&self.selection);
				}
				Task::SetModel(id) => {
					self.selection.model = id;
					models::save_selection(&self.selection);
				}
				Task::Rescan => {
					self.entries = models::list_models();
				}
			}
			changed = true;
		}
		if changed {
			layout.remove_children(self.root_id);
			fill(layout, parser_state, doc_params, self.root_id, &self.tasks, &self.selection, &self.entries)?;
		}
		Ok(())
	}
}

#[allow(clippy::too_many_arguments)]
pub(super) fn choice_button<T: Clone + 'static>(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	parent: WidgetID,
	id: &str,
	text: &str,
	selected: bool,
	tasks: &Tasks<T>,
	task: T,
) -> anyhow::Result<()> {
	let mut params = TemplateParams::new();
	params.insert("id", id);
	params.insert("text", text);
	params.insert("border", if selected { "primary" } else { "outline" });
	params.insert("color", if selected { "background_contrast" } else { "background_contrast(transparent)" });
	params.insert("text_color", if selected { "primary" } else { "on_background_variant" });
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

pub(super) fn row(layout: &mut wgui::layout::Layout, parent: WidgetID) -> anyhow::Result<WidgetID> {
	let (pair, _) = layout.add_child(
		parent,
		wgui::widget::div::WidgetDiv::create(),
		wgui::taffy::Style {
			flex_direction: wgui::taffy::FlexDirection::Row,
			flex_wrap: wgui::taffy::FlexWrap::Wrap,
			gap: wgui::taffy::prelude::length(6.0_f32),
			..Default::default()
		},
	)?;
	Ok(pair.id)
}

pub(super) fn hint(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	parent: WidgetID,
	text: &str,
) -> anyhow::Result<()> {
	let mut p = TemplateParams::new();
	p.insert("text", text);
	parser_state.instantiate_template(doc_params, "HintText", layout, parent, p)?;
	Ok(())
}

fn fill(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	tasks: &Tasks<Task>,
	selection: &Selection,
	entries: &[ModelEntry],
) -> anyhow::Result<()> {
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"3D-модель контролера на місці справжнього, поки WayVR показує екрани й меню. Зміна діє одразу, перезапуск не потрібен.",
	)?;

	let onoff = row(layout, root)?;
	choice_button(
		layout, parser_state, doc_params, onoff, "ctrl_on", "Показувати",
		selection.enabled, tasks, Task::SetEnabled(true),
	)?;
	choice_button(
		layout, parser_state, doc_params, onoff, "ctrl_off", "Не показувати",
		!selection.enabled, tasks, Task::SetEnabled(false),
	)?;

	hint(layout, parser_state, doc_params, root, "Модель:")?;
	let cards = row(layout, root)?;
	// the choice that is really in use: the saved one, or the first model when it is gone
	let active = entries
		.iter()
		.find(|e| e.id == selection.model)
		.or_else(|| entries.first())
		.map(|e| e.id.clone());
	if entries.is_empty() {
		hint(layout, parser_state, doc_params, cards, "Моделей не знайдено.")?;
	}
	for (i, e) in entries.iter().enumerate() {
		let text = if e.author.is_empty() { e.name.clone() } else { format!("{} — {}", e.name, e.author) };
		choice_button(
			layout, parser_state, doc_params, cards, &format!("ctrl_model_{i}"), &text,
			active.as_deref() == Some(e.id.as_str()), tasks, Task::SetModel(e.id.clone()),
		)?;
	}

	choice_button(
		layout, parser_state, doc_params, root, "ctrl_rescan", "Оновити список",
		false, tasks, Task::Rescan,
	)?;
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"Свої моделі: папки в ~/.config/wayvr/controllers (приклад і опис формату — там само, README.md).",
	)?;
	Ok(())
}
