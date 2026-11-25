//! «Верхня смуга клавіатури»: which elements the strip over the keyboard has, their order, names
//! and sizes. Data: `wlx_common::topbar`; the keyboard rebuilds the strip at once.
//! Created with Claude (AI).

use std::{cell::RefCell, rc::Rc};

use wgui::{
	components::{button::ComponentButton, checkbox::ComponentCheckbox, editbox::ComponentEditBox, slider::ComponentSlider},
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::{
	topbar::{self, Entry},
	watch_buttons::{BUILTIN, all_buttons},
};

use crate::tab::settings::macros::{MacroParams, options_category_text};

#[derive(Clone)]
enum Task {
	Up(usize),
	Down(usize),
	Shown(usize, bool),
	Scale(usize, f32),
	Delete(usize),
	Add(String),
	StripScale(f32),
	Reset,
}

pub struct State {
	tasks: Tasks<Task>,
	list_id: WidgetID,
	seen_version: u64,
	names: Rc<RefCell<Vec<(usize, Rc<ComponentEditBox>)>>>,
}

fn title_of(id: &str, config: &wlx_common::config::GeneralConfig) -> String {
	match id {
		"dashboard" => "Кнопка «Параметри»".into(),
		"monitors" => "Монітори (слово перед номером)".into(),
		"apps" => "Програми".into(),
		"burger" => "Меню (бургер)".into(),
		"pencil" => "✎ Налаштувати смугу".into(),
		"desk" => "◀ Стільниця N ▶".into(),
		"clock" => "Годинник".into(),
		"sep" => "│ роздільник".into(),
		"spacer" => "⟷ порожнє місце".into(),
		other => {
			if let Some(b) = other.strip_prefix("act:") {
				BUILTIN.iter().find(|(i, _)| *i == b).map_or_else(|| b.to_string(), |(_, t)| (*t).to_string())
			} else if let Some(p) = other.strip_prefix("plug:") {
				all_buttons(config)
					.into_iter()
					.find(|x| x.id == p)
					.map_or_else(|| p.to_string(), |x| x.title)
			} else {
				other.to_string()
			}
		}
	}
}

fn renamable(id: &str) -> bool {
	matches!(id, "dashboard" | "monitors" | "burger") || id.starts_with("act:") || id.starts_with("plug:")
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Верхня смуга клавіатури", "@/dashboard/watch.svg")?;
		let tasks = Tasks::<Task>::new();
		let t = topbar::snapshot();

		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			"Смуга над клавіатурою (монітори, годинник, стільниці). Порядок — стрілками, назва — у полі, розмір — повзунком, ✕ прибирає. Нове додається знизу.".to_string(),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;

		// the strip's height
		{
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", "Висота смуги (розмір кнопок)");
			p.insert_rc("value", t.strip_scale.to_string().into());
			p.insert_rc("min", "0.6".into());
			p.insert_rc("max", "1.6".into());
			p.insert_rc("step", "0.05".into());
			mp.parser_state
				.instantiate_template(mp.doc_params, "SliderSetting", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentSlider>(&id)?.on_value_changed(Box::new({
				let tasks = tasks.clone();
				move |_c, e| tasks.push(Task::StripScale(e.value))
			}));
		}

		// reset
		{
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", "Скинути смугу до стандартної");
			p.insert("tooltip", "Усі елементи, порядок, назви й розміри як за замовчуванням");
			p.insert("icon", "@/dashboard/back.svg");
			mp.parser_state
				.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Reset);
					Ok(())
				}
			}));
		}

		// the list lives in its own box so it can be rebuilt
		let (w, _) = mp.layout.add_child(
			c,
			wgui::widget::div::WidgetDiv::create(),
			wgui::taffy::Style {
				flex_direction: wgui::taffy::FlexDirection::Column,
				gap: wgui::taffy::prelude::length(6.0_f32),
				..Default::default()
			},
		)?;
		let list_id = w.id;

		// add buttons: separators, the watch's actions and the user's own buttons
		let mut to_add: Vec<(String, String)> = vec![
			("sep".into(), "│ роздільник".into()),
			("spacer".into(), "⟷ порожнє місце".into()),
		];
		for (id, title) in BUILTIN {
			if *id != "dashboard" {
				to_add.push((format!("act:{id}"), (*title).to_string()));
			}
		}
		for b in all_buttons(mp.config) {
			if b.plugin.is_some() {
				to_add.push((format!("plug:{}", b.id), b.title));
			}
		}
		for (key, title) in to_add {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("text", format!("Додати: {title}"));
			p.insert("tooltip", "Додати в кінець смуги");
			p.insert("icon", "@/dashboard/add.svg");
			mp.parser_state
				.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Add(key.clone()));
					Ok(())
				}
			}));
		}

		let names = Rc::new(RefCell::new(Vec::new()));
		let mut me = State { tasks, list_id, seen_version: topbar::version(), names };
		me.fill(mp.layout, mp.parser_state, mp.doc_params, mp.config)?;
		Ok(me)
	}

	fn fill(
		&mut self,
		layout: &mut Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
		config: &wlx_common::config::GeneralConfig,
	) -> anyhow::Result<()> {
		self.names.borrow_mut().clear();
		let t = topbar::snapshot();
		for (i, e) in t.items.iter().enumerate() {
			let id = format!("topbar_{i}");
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("title", title_of(&e.id, config));
			p.insert("name", e.name.as_deref().unwrap_or(""));
			p.insert("checked", if e.hidden { "0" } else { "1" });
			p.insert("border", if e.hidden { "outline" } else { "primary" });
			p.insert_rc("scale", e.scale.to_string().into());
			parser_state.instantiate_template(doc_params, "TopbarRow", layout, self.list_id, p)?;

			let tasks = self.tasks.clone();
			let click = |tasks: &Tasks<Task>, task: Task| -> Rc<dyn Fn(&mut wgui::event::CallbackDataCommon, wgui::components::button::ButtonClickEvent) -> anyhow::Result<()>> {
				let tasks = tasks.clone();
				Rc::new(move |_c, _e| {
					tasks.push(task.clone());
					Ok(())
				})
			};
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_up"))?.on_click(click(&tasks, Task::Up(i)));
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_down"))?.on_click(click(&tasks, Task::Down(i)));
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_del"))?.on_click(click(&tasks, Task::Delete(i)));
			parser_state.fetch_component_as::<ComponentCheckbox>(&format!("{id}_on"))?.on_toggle(Box::new({
				let tasks = tasks.clone();
				move |_c, ev| {
					tasks.push(Task::Shown(i, ev.checked));
					Ok(())
				}
			}));
			parser_state.fetch_component_as::<ComponentSlider>(&format!("{id}_sc"))?.on_value_changed(Box::new({
				let tasks = tasks.clone();
				move |_c, ev| tasks.push(Task::Scale(i, ev.value))
			}));
			if renamable(&e.id) {
				let eb = parser_state.fetch_component_as::<ComponentEditBox>(&format!("{id}_name"))?;
				self.names.borrow_mut().push((i, eb));
			}
		}
		Ok(())
	}

	pub fn update(
		&mut self,
		layout: &mut Layout,
		parser_state: &mut ParserState,
		doc_params: &ParseDocumentParams,
		config: &wlx_common::config::GeneralConfig,
	) -> anyhow::Result<()> {
		let mut structural = false;
		let mut touched = false;

		// names typed into the boxes
		let typed: Vec<(usize, String)> = self.names.borrow().iter().map(|(i, eb)| (*i, eb.get_text().clone())).collect();
		let snap = topbar::snapshot();
		for (i, text) in typed {
			if let Some(e) = snap.items.get(i)
				&& e.name.clone().unwrap_or_default() != text
			{
				topbar::edit(|t| {
					if let Some(e) = t.items.get_mut(i) {
						e.name = if text.trim().is_empty() { None } else { Some(text) };
					}
				});
				touched = true;
			}
		}

		for task in self.tasks.drain() {
			touched = true;
			match task {
				Task::Up(i) if i > 0 => {
					topbar::edit(|t| t.items.swap(i, i - 1));
					structural = true;
				}
				Task::Down(i) => {
					topbar::edit(|t| {
						if i + 1 < t.items.len() {
							t.items.swap(i, i + 1);
						}
					});
					structural = true;
				}
				Task::Up(_) => {}
				Task::Shown(i, on) => {
					topbar::edit(|t| {
						if let Some(e) = t.items.get_mut(i) {
							e.hidden = !on;
						}
					});
					structural = true;
				}
				Task::Scale(i, v) => topbar::edit(|t| {
					if let Some(e) = t.items.get_mut(i) {
						e.scale = v;
					}
				}),
				Task::Delete(i) => {
					topbar::edit(|t| {
						if i < t.items.len() {
							t.items.remove(i);
						}
					});
					structural = true;
				}
				Task::Add(id) => {
					topbar::edit(|t| t.items.push(Entry { id, hidden: false, name: None, scale: 1.0 }));
					structural = true;
				}
				Task::StripScale(v) => topbar::edit(|t| t.strip_scale = v),
				Task::Reset => {
					topbar::reset();
					structural = true;
				}
			}
		}

		let v = topbar::version();
		if touched {
			self.seen_version = v;
		} else if v != self.seen_version {
			self.seen_version = v;
			structural = true;
		}
		if structural {
			layout.remove_children(self.list_id);
			self.fill(layout, parser_state, doc_params, config)?;
		}
		Ok(())
	}
}
