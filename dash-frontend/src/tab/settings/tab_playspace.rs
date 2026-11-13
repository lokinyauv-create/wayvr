//! "Зона (простір гри)": the play space can be moved with the controllers only while a chosen game is
//! running; after it closes the space goes back to the default place. Written to
//! `~/.config/wayvr/playspace_games.json`; WayVR notices a change within seconds.
//! Created with Claude (AI).

use wgui::{
	layout::WidgetID,
	parser::{ParseDocumentParams, ParserState},
	task::Tasks,
};
use wlx_common::playspace_gate::{self as gate, Gate, Pick};

use super::tab_controllers::{choice_button, hint, row};
use crate::tab::settings::macros::{MacroParams, options_category_text};

#[derive(Clone)]
enum Task {
	SetEnabled(bool),
	ToggleGame(String),
	Show(Source),
	AddPick(Pick),
	RemovePick(usize),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Source {
	Steam,
	Apps,
}

/// An entry of a picker list: the name shown and what to look for in the running processes
#[derive(Clone)]
pub struct Option2 {
	pub label: String,
	pub patterns: Vec<String>,
}

/// The apps of the whole system (as in the "Застосунки" tab): the name and the program it starts
pub fn apps_from_entries(entries: impl Iterator<Item = (String, String, String)>) -> Vec<Option2> {
	let mut out: Vec<Option2> = entries
		.filter_map(|(name, exec, args)| {
			let base = std::path::Path::new(&exec).file_name()?.to_string_lossy().to_lowercase();
			let pat = if matches!(base.as_str(), "flatpak" | "env" | "sh" | "bash" | "steam") {
				// a wrapper: look for the app inside the arguments (flatpak id, steam://rungameid/..)
				args.split_whitespace().rev().find(|a| a.contains('.') || a.contains("://")).map(|a| a.to_lowercase())?
			} else {
				base
			};
			Some(Option2 { label: name, patterns: vec![pat] })
		})
		.collect();
	out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
	out.dedup_by(|a, b| a.label == b.label);
	out
}

fn steam_games() -> Vec<Option2> {
	let Ok(steam) = crate::util::steam_utils::SteamUtils::new() else {
		return Vec::new();
	};
	steam
		.list_installed_games(crate::util::steam_utils::GameSortMethod::NameAsc)
		.unwrap_or_default()
		.into_iter()
		.map(|g| Option2 { label: g.name, patterns: vec![format!("appid={} ", g.app_id)] })
		.collect()
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	gate: Gate,
	apps: Vec<Option2>,
	steam: Vec<Option2>,
	show: Option<Source>,
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID, apps: Vec<Option2>) -> anyhow::Result<State> {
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
		let mut me = State { tasks, root_id, gate, apps, steam: Vec::new(), show: None };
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
				Task::Show(s) => {
					self.show = if self.show == Some(s) { None } else { Some(s) };
					if self.show == Some(Source::Steam) {
						self.steam = steam_games();
					}
				}
				Task::AddPick(p) => {
					if !self.gate.picks.contains(&p) {
						self.gate.picks.push(p);
						gate::save(&self.gate);
					}
				}
				Task::RemovePick(i) => {
					if i < self.gate.picks.len() {
						self.gate.picks.remove(i);
						gate::save(&self.gate);
					}
				}
			}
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
		fill(layout, parser_state, doc_params, self.root_id, &self.tasks, &self.gate, self.show, &self.steam, &self.apps)
	}
}

fn fill(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	tasks: &Tasks<Task>,
	g: &Gate,
	show: Option<Source>,
	steam: &[Option2],
	apps: &[Option2],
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
	// what was picked from Steam / the apps list: tap to remove
	if !g.picks.is_empty() {
		hint(layout, parser_state, doc_params, root, "Обрані (натисни, щоб прибрати):")?;
		let chosen = row(layout, root)?;
		for (i, p) in g.picks.iter().enumerate() {
			choice_button(
				layout, parser_state, doc_params, chosen, &format!("ps_pick_{i}"), &p.label,
				true, tasks, Task::RemovePick(i),
			)?;
		}
	}

	let src = row(layout, root)?;
	choice_button(
		layout, parser_state, doc_params, src, "ps_src_steam", "Обрати зі Steam",
		show == Some(Source::Steam), tasks, Task::Show(Source::Steam),
	)?;
	choice_button(
		layout, parser_state, doc_params, src, "ps_src_apps", "Обрати із застосунків",
		show == Some(Source::Apps), tasks, Task::Show(Source::Apps),
	)?;
	if let Some(s) = show {
		let list = if s == Source::Steam { steam } else { apps };
		let pfx = if s == Source::Steam { "ps_s" } else { "ps_a" };
		let cards = row(layout, root)?;
		if list.is_empty() {
			hint(layout, parser_state, doc_params, cards, "Список порожній.")?;
		}
		for (i, o) in list.iter().enumerate() {
			let pick = Pick { label: o.label.clone(), patterns: o.patterns.clone() };
			choice_button(
				layout, parser_state, doc_params, cards, &format!("{pfx}_{i}"), &o.label,
				g.picks.contains(&pick), tasks, Task::AddPick(pick),
			)?;
		}
	}
	hint(
		layout,
		parser_state,
		doc_params,
		root,
		"Гру можна обрати зі Steam або зі списку застосунків. Вона вважається запущеною, поки працює її процес.",
	)?;
	Ok(())
}
