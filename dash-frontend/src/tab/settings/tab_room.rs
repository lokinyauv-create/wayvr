//! «Кімната»: own walls and furniture that glow near the headset, controllers and trackers.
//! The list and the drawing live in `wlx_common::room`; the grid is drawn by `wayvr::overlays::room`.
//! Created with Claude (AI).

use std::{cell::RefCell, rc::Rc};

use wgui::{
	components::{ComponentTrait, button::ComponentButton, checkbox::ComponentCheckbox, editbox::ComponentEditBox, slider::ComponentSlider},
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::room::{self, ICONS, RoomAction, RoomKind};

use crate::tab::settings::macros::{MacroParams, options_category_text};

#[derive(Clone)]
enum Task {
	Add(&'static str, &'static str),
	Delete(u32),
	Enabled(u32, bool),
	Opacity(u32, f32),
	Distance(u32, f32),
	NextIcon(u32),
	Redraw(u32),
	ShowAll(bool),
	DefaultDistance(f32),
	WallHeight(f32),
	Haptics(bool),
}

pub struct State {
	tasks: Tasks<Task>,
	list_id: WidgetID,
	seen_version: u64,
	names: Rc<RefCell<Vec<(u32, Rc<ComponentEditBox>)>>>,
}

fn icon_title(icon: &str) -> &'static str {
	ICONS.iter().find(|(i, _)| *i == icon).map_or("Інше", |(_, t)| t)
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Кімната", "@/dashboard/room-wall.svg")?;
		let tasks = Tasks::<Task>::new();
		let data = room::snapshot();

		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			"Свої стіни й меблі: сітка світиться лише поруч із шоломом, контролерами й трекерами. «Стіна»: тримай тригер і веди контролером по підлозі вздовж стіни. Інші речі: торкнись тригером двох протилежних верхніх кутів поверхні.".to_string(),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;

		// general switches
		let mut add_checkbox = |mp: &mut MacroParams, text: &str, checked: bool, task: fn(bool) -> Task| -> anyhow::Result<()> {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert("checked", if checked { "1" } else { "0" });
			mp.parser_state
				.instantiate_template(mp.doc_params, "CheckBoxSetting", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentCheckbox>(&id)?.on_toggle(Box::new({
				let tasks = tasks.clone();
				move |_c, e| {
					tasks.push(task(e.checked));
					Ok(())
				}
			}));
			Ok(())
		};
		add_checkbox(mp, "Показувати кімнату (годинник теж вмикає/вимикає)", data.show_all, Task::ShowAll)?;
		add_checkbox(mp, "Легка вібрація, коли рука майже торкається", data.haptics, Task::Haptics)?;

		let mut add_slider = |mp: &mut MacroParams, text: &str, v: f32, min: f32, max: f32, task: fn(f32) -> Task| -> anyhow::Result<()> {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert_rc("value", v.to_string().into());
			p.insert_rc("min", min.to_string().into());
			p.insert_rc("max", max.to_string().into());
			p.insert_rc("step", "0.05".into());
			mp.parser_state
				.instantiate_template(mp.doc_params, "SliderSetting", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentSlider>(&id)?.on_value_changed(Box::new({
				let tasks = tasks.clone();
				move |_c, e| tasks.push(task(e.value))
			}));
			Ok(())
		};
		add_slider(mp, "Відстань за замовчуванням, м", data.default_distance, 0.2, 2.0, Task::DefaultDistance)?;
		add_slider(mp, "Висота стіни, м", data.wall_height, 1.0, 4.0, Task::WallHeight)?;

		// add buttons: one per kind
		for (icon, title) in ICONS {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", &format!("Додати: {title}"));
			p.insert("tooltip", "Намалювати контролером");
			p.insert_str("icon", format!("@/dashboard/room-{icon}.svg"));
			mp.parser_state
				.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
			let icon: &'static str = icon;
			let title: &'static str = title;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Add(icon, title));
					Ok(())
				}
			}));
		}

		// the list lives in its own box so it can be rebuilt
		let list_id = {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let (w, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Column,
					gap: wgui::taffy::prelude::length(8.0_f32),
					..Default::default()
				},
			)?;
			let _ = id;
			w.id
		};

		let names = Rc::new(RefCell::new(Vec::new()));
		let mut me = State { tasks, list_id, seen_version: room::version(), names };
		me.fill(mp.layout, mp.parser_state, mp.doc_params)?;
		Ok(me)
	}

	fn fill(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams) -> anyhow::Result<()> {
		self.names.borrow_mut().clear();
		let data = room::snapshot();
		for it in &data.items {
			let id = format!("room_{}", it.id);
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("name", &it.name);
			p.insert_str("icon", format!("@/dashboard/room-{}.svg", it.icon));
			p.insert("checked", if it.enabled { "1" } else { "0" });
			p.insert("border", if it.enabled { "primary" } else { "outline" });
			p.insert_rc("opacity", it.opacity.to_string().into());
			p.insert_rc("distance", it.distance.to_string().into());
			parser_state.instantiate_template(doc_params, "RoomRow", layout, self.list_id, p)?;

			let tid = it.id;
			let tasks = self.tasks.clone();
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_icon"))?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::NextIcon(tid));
					Ok(())
				}
			}));
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_redraw"))?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Redraw(tid));
					Ok(())
				}
			}));
			parser_state.fetch_component_as::<ComponentButton>(&format!("{id}_del"))?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Delete(tid));
					Ok(())
				}
			}));
			parser_state.fetch_component_as::<ComponentCheckbox>(&format!("{id}_on"))?.on_toggle(Box::new({
				let tasks = tasks.clone();
				move |_c, e| {
					tasks.push(Task::Enabled(tid, e.checked));
					Ok(())
				}
			}));
			parser_state.fetch_component_as::<ComponentSlider>(&format!("{id}_op"))?.on_value_changed(Box::new({
				let tasks = tasks.clone();
				move |_c, e| tasks.push(Task::Opacity(tid, e.value))
			}));
			parser_state.fetch_component_as::<ComponentSlider>(&format!("{id}_dist"))?.on_value_changed(Box::new({
				let tasks = tasks.clone();
				move |_c, e| tasks.push(Task::Distance(tid, e.value))
			}));
			let eb = parser_state.fetch_component_as::<ComponentEditBox>(&format!("{id}_name"))?;
			self.names.borrow_mut().push((tid, eb));
		}
		Ok(())
	}

	pub fn update(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams) -> anyhow::Result<()> {
		let mut structural = false;
		let mut touched = false;

		// names typed into the boxes
		let typed: Vec<(u32, String)> = self.names.borrow().iter().map(|(id, eb)| (*id, eb.get_text().clone())).collect();
		let snap = room::snapshot();
		for (id, text) in typed {
			if snap.items.iter().any(|i| i.id == id && i.name != text) {
				room::edit(|d| {
					if let Some(i) = d.items.iter_mut().find(|i| i.id == id) {
						i.name = text;
					}
				});
				touched = true;
			}
		}

		for task in self.tasks.drain() {
			touched = true;
			match task {
				Task::Add(icon, title) => {
					let n = snap.items.iter().filter(|i| i.icon == icon).count() + 1;
					let name = if n == 1 { title.to_string() } else { format!("{title} {n}") };
					room::set_action(if icon == "wall" {
						RoomAction::AddWall { name, icon: icon.into() }
					} else {
						RoomAction::AddBox { name, icon: icon.into() }
					});
				}
				Task::Delete(id) => {
					room::edit(|d| d.items.retain(|i| i.id != id));
					structural = true;
				}
				Task::Enabled(id, v) => {
					room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.enabled = v));
					structural = true; // the frame colour changes
				}
				Task::Opacity(id, v) => room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.opacity = v)),
				Task::Distance(id, v) => room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.distance = v)),
				Task::NextIcon(id) => {
					room::edit(|d| {
						for i in d.items.iter_mut().filter(|i| i.id == id) {
							// a wall stays a wall, a box takes the other icons
							let pool: Vec<&str> = ICONS
								.iter()
								.map(|(n, _)| *n)
								.filter(|n| (i.kind == RoomKind::Wall) == (*n == "wall"))
								.collect();
							if pool.len() > 1 {
								let pos = pool.iter().position(|n| *n == i.icon).unwrap_or(0);
								i.icon = pool[(pos + 1) % pool.len()].to_string();
							}
						}
					});
					structural = true;
				}
				Task::Redraw(id) => room::set_action(RoomAction::Redraw(id)),
				Task::ShowAll(v) => room::edit(|d| d.show_all = v),
				Task::DefaultDistance(v) => room::edit(|d| d.default_distance = v),
				Task::WallHeight(v) => room::edit(|d| d.wall_height = v),
				Task::Haptics(v) => room::edit(|d| d.haptics = v),
			}
		}

		let v = room::version();
		if touched {
			// our own edits do not need a rebuild unless the list itself changed
			self.seen_version = v;
		} else if v != self.seen_version {
			// something was added or changed in VR
			self.seen_version = v;
			structural = true;
		}
		if structural {
			layout.remove_children(self.list_id);
			self.fill(layout, parser_state, doc_params)?;
		}
		Ok(())
	}
}

#[allow(dead_code)]
fn _t(i: &str) -> &'static str {
	icon_title(i)
}
