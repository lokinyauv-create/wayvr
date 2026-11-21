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
	macros::{MacroParams, options_category_text, options_slider_f32},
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
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Контролери", "@/dashboard/vr.svg")?;
		// how hard the grip has to be squeezed to grab an overlay (applies at once)
		options_slider_f32(mp, c, SettingType::GrabSensitivity, 0.15, 0.8, 0.05)?;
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
		Ok(State { tasks, root_id, selection, entries })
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
