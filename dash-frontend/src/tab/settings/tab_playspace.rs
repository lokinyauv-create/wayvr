//! "Зона (простір гри)": the play space can be moved with the controllers only while a chosen game is
//! running; after it closes the space goes back to the default place. Written to
//! `~/.config/wayvr/playspace_games.json`; WayVR notices a change within seconds.
//! Created with Claude (AI).

use wgui::{
	layout::WidgetID,
	parser::{ParseDocumentParams, ParserState},
	task::Tasks,
};
use wlx_common::playspace_gate::{self as gate, Gate};

use super::tab_controllers::{choice_button, hint, row};
use crate::tab::settings::macros::{MacroParams, options_category_text};

#[derive(Clone)]
enum Task {
	SetEnabled(bool),
	ToggleGame(String),
	Rescan,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	gate: Gate,
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Зона (простір гри)", "@/dashboard/controller.svg")?;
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
		let gate = gate::load();
		fill(mp.layout, mp.parser_state, mp.doc_params, root_id, &tasks, &gate)?;
		Ok(State { tasks, root_id, gate })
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
					self.gate.enabled = on;
					gate::save(&self.gate);
				}
				Task::ToggleGame(g) => {
					if let Some(i) = self.gate.games.iter().position(|x| *x == g) {
						self.gate.games.remove(i);
					} else {
						self.gate.games.push(g);
					}
					gate::save(&self.gate);
				}
				Task::Rescan => {}
			}
			changed = true;
		}
		if changed {
			layout.remove_children(self.root_id);
			fill(layout, parser_state, doc_params, self.root_id, &self.tasks, &self.gate)?;
		}
		Ok(())
	}
}

fn fill(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	tasks: &Tasks<Task>,
	g: &Gate,
) -> anyhow::Result<()> {
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"Зону (підлогу, поворот, зсув контролерами) можна рухати лише поки запущена вибрана гра. Коли гру закрито, зона сама стає на стандартне місце.",
	)?;
	let onoff = row(layout, root)?;
	choice_button(
		layout, parser_state, doc_params, onoff, "ps_on", "Лише в іграх",
		g.enabled, tasks, Task::SetEnabled(true),
	)?;
	choice_button(
		layout, parser_state, doc_params, onoff, "ps_off", "Завжди можна",
		!g.enabled, tasks, Task::SetEnabled(false),
	)?;

	hint(layout, parser_state, doc_params, root, "Ігри (натисни, щоб додати або прибрати):")?;
	let cards = row(layout, root)?;
	for (i, name) in gate::candidates(&g.games).iter().enumerate() {
		choice_button(
			layout, parser_state, doc_params, cards, &format!("ps_game_{i}"), name,
			g.games.contains(name), tasks, Task::ToggleGame(name.clone()),
		)?;
	}
	choice_button(
		layout, parser_state, doc_params, root, "ps_rescan", "Оновити список",
		false, tasks, Task::Rescan,
	)?;
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"Список бере імена з VR Auto Launcher. Свою гру можна дописати в ~/.config/wayvr/playspace_games.json (частина назви процесу малими літерами).",
	)?;
	Ok(())
}
