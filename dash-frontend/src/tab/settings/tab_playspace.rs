//! "Зона (простір гри)": the play space can be moved with the controllers only while a chosen game is
//! running; after it closes the space goes back to the default place. Written to
//! `~/.config/wayvr/playspace_games.json`; WayVR notices a change within seconds.
//! A game is picked on the Games / Apps tab itself (pick mode, see `util::pick_mode`).
//! Created with Claude (AI).

use wgui::{
	i18n::Translation,
	layout::WidgetID,
	parser::{ParseDocumentParams, ParserState},
	task::Tasks,
};
use wlx_common::playspace_gate::{self as gate, Gate};

use super::tab_controllers::{choice_button, hint, row};
use crate::{
	frontend::{FrontendTask, FrontendTasks},
	tab::{TabType, settings::macros::{MacroParams, options_category_text}},
	util::pick_mode::{self, Kind},
};

#[derive(Clone)]
enum Task {
	SetEnabled(bool),
	ToggleGame(String),
	Go(Kind),
	RemovePick(usize),
}

pub struct State {
	tasks: Tasks<Task>,
	frontend_tasks: FrontendTasks,
	root_id: WidgetID,
	gate: Gate,
	gate_mtime: Option<std::time::SystemTime>,
}

/// What to look for in the processes of an app that starts `exec args`
pub fn pattern_for_exec(exec: &str, args: &str) -> Option<String> {
	let base = std::path::Path::new(exec).file_name()?.to_string_lossy().to_lowercase();
	if matches!(base.as_str(), "flatpak" | "env" | "sh" | "bash" | "steam") {
		// a wrapper: look for the app inside the arguments (flatpak id, steam://rungameid/..)
		args.split_whitespace().rev().find(|a| a.contains('.') || a.contains("://")).map(|a| a.to_lowercase())
	} else {
		Some(base)
	}
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID, frontend_tasks: FrontendTasks) -> anyhow::Result<State> {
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
		let me = State {
			tasks: Tasks::<Task>::new(),
			frontend_tasks,
			root_id,
			gate: gate::load(),
			gate_mtime: gate::mtime(),
		};
		me.refill(mp.layout, mp.parser_state, mp.doc_params)?;
		Ok(me)
	}

	pub fn update(
		&mut self,
		layout: &mut wgui::layout::Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		let mut changed = false;
		// a game was picked on the other tab
		let mt = gate::mtime();
		if mt != self.gate_mtime {
			self.gate_mtime = mt;
			self.gate = gate::load();
			changed = true;
		}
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
				Task::Go(kind) => {
					pick_mode::start(kind);
					let (tab, text) = if kind == Kind::Steam {
						(TabType::Games, "Обери гру зі Steam: натисни на її обкладинку")
					} else {
						(TabType::Apps, "Обери застосунок: натисни на його іконку")
					};
					self.frontend_tasks.push(FrontendTask::PushToast(Translation::from_raw_text(text)));
					self.frontend_tasks.push(FrontendTask::SetTab(tab));
				}
				Task::RemovePick(i) => {
					if i < self.gate.picks.len() {
						self.gate.picks.remove(i);
						gate::save(&self.gate);
					}
				}
			}
			self.gate_mtime = gate::mtime();
			changed = true;
		}
		if changed {
			layout.remove_children(self.root_id);
			self.refill(layout, parser_state, doc_params)?;
		}
		Ok(())
	}

	fn refill(
		&self,
		layout: &mut wgui::layout::Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
	) -> anyhow::Result<()> {
		fill(layout, parser_state, doc_params, self.root_id, &self.tasks, &self.gate)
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

	hint(layout, parser_state, doc_params, root, "Ігри (натисни, щоб прибрати):")?;
	let cards = row(layout, root)?;
	for (i, name) in gate::candidates(&g.games).iter().enumerate() {
		choice_button(
			layout, parser_state, doc_params, cards, &format!("ps_game_{i}"), name,
			g.games.contains(name), tasks, Task::ToggleGame(name.clone()),
		)?;
	}
	for (i, p) in g.picks.iter().enumerate() {
		choice_button(
			layout, parser_state, doc_params, cards, &format!("ps_pick_{i}"), &p.label,
			true, tasks, Task::RemovePick(i),
		)?;
	}

	let src = row(layout, root)?;
	choice_button(
		layout, parser_state, doc_params, src, "ps_src_steam", "Обрати зі Steam",
		false, tasks, Task::Go(Kind::Steam),
	)?;
	choice_button(
		layout, parser_state, doc_params, src, "ps_src_apps", "Обрати із застосунків",
		false, tasks, Task::Go(Kind::Apps),
	)?;
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"Відкриється розділ «Ігри» або «Застосунки». Натисни на плитку гри: вона додасться сюди, а гру не буде запущено.",
	)?;
	Ok(())
}
