//! «Кімната»: own walls and furniture that glow near the headset, controllers and trackers.
//! The list and the drawing live in `wlx_common::room`; the grid is drawn by `wayvr::overlays::room`.
//! Created with Claude (AI).

use std::{cell::RefCell, collections::HashSet, rc::Rc};

use wgui::{
	components::{ComponentTrait, button::ComponentButton, checkbox::ComponentCheckbox, editbox::ComponentEditBox, slider::ComponentSlider},
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};
use wlx_common::{
	config_io,
	room::{self, Anchor, ICONS, Pattern, RoomAction, RoomKind, Style},
	room_style::{self, PRESET_COLORS},
};

use crate::tab::settings::macros::{MacroParams, options_category_text};

/// what the next tap on «Сюди» moves
#[derive(Clone, Copy, PartialEq, Debug)]
enum MoveSrc {
	Item(u32),
	Selected,
}

/// whose look the editor under a row changes
#[derive(Clone, Copy, PartialEq, Debug)]
enum StyleTarget {
	Item(u32),
	Folder(u32),
	/// all chosen things
	Selected,
}

/// one change of the look made in the editor
#[derive(Clone, Copy, Debug)]
enum StyleEdit {
	Color(Option<[f32; 3]>),
	Pattern(Pattern),
	Line(f32),
	Cell(f32),
	Glow(f32),
	Fill(f32),
}

#[derive(Clone)]
enum Task {
	NewFolder,
	FolderOpen(u32),
	FolderEnabled(u32, bool),
	FolderBrightness(u32, f32),
	FolderMove(u32, i32),
	/// folder id, also delete the things in it
	FolderDelete(u32, bool),
	FolderSelectAll(u32),
	ItemMove(u32, i32),
	StartMove(MoveSrc),
	/// the folder that gets the thing(s) picked with `StartMove` (None = the top level)
	MoveHere(Option<u32>),
	MoveItemOut(u32),
	CancelMove,
	Select(u32, bool),
	SelectClear,
	SelectAll,
	/// open the look editor (tapping the same target again closes it)
	StyleOpen(StyleTarget),
	StyleClose,
	StyleReset,
	StyleEdit(StyleEdit),
	Add(&'static str, &'static str),
	Delete(u32),
	Enabled(u32, bool),
	Opacity(u32, f32),
	Distance(u32, f32),
	NextIcon(u32),
	Redraw(u32),
	/// drag the faces of a finished box by handles
	Edit(u32),
	/// the anchor of one thing («Перемалювати») goes to the next one
	ItemAnchor(u32),
	/// the anchor the next drawn box gets
	NextAnchor(Anchor),
	ShowAll(bool),
	DefaultDistance(f32),
	WallHeight(f32),
	Haptics(bool),
	Ortho(bool),
	/// «Стіни по кутах» buttons
	Chain(RoomAction),
	Import,
	RemoveImported,
	/// move / turn everything imported: dx, dz in metres, turn in degrees
	Shift(f32, f32, f32),
}

pub struct State {
	tasks: Tasks<Task>,
	list_id: WidgetID,
	/// the buttons «Низ / Центр / Верх / Готово» before the add buttons (rebuilt when the choice changes)
	anchor_id: WidgetID,
	seen_version: u64,
	/// result of the last import / shift, shown above the list
	status: String,
	names: Rc<RefCell<Vec<(u32, Rc<ComponentEditBox>)>>>,
	folder_names: Rc<RefCell<Vec<(u32, Rc<ComponentEditBox>)>>>,
	/// the things ticked with «Вибрати»
	selected: HashSet<u32>,
	/// a thing (or the chosen ones) waits for a tap on «Сюди»
	moving: Option<MoveSrc>,
	style_target: Option<StyleTarget>,
	/// the hint line of «Стіни по кутах» shown last (the list is rebuilt when it changes)
	last_hint: String,
}

/// buttons that move / turn the imported set: (text, dx m, dz m, turn degrees)
const NUDGES: [(&str, f32, f32, f32); 6] = [
	("X −5 см", -0.05, 0.0, 0.0),
	("X +5 см", 0.05, 0.0, 0.0),
	("Z −5 см", 0.0, -0.05, 0.0),
	("Z +5 см", 0.0, 0.05, 0.0),
	("Поворот ↺ 1°", 0.0, 0.0, 1.0),
	("Поворот ↻ 1°", 0.0, 0.0, -1.0),
];

fn room_import_path() -> std::path::PathBuf {
	config_io::get_config_root().join("room-import.json")
}

/// Read `room-import.json` and put its walls and things into the room; returns the text to show
fn import_from_file() -> String {
	let path = room_import_path();
	let text = match std::fs::read_to_string(&path) {
		Ok(t) => t,
		Err(_) => {
			let m = format!("Поклади room.json у {}", path.display());
			log::info!("room import: {m}");
			return m;
		}
	};
	match room::import_hf_room(&text) {
		Err(e) => {
			log::warn!("room import: {e}");
			e
		}
		Ok(rep) => {
			let summary = rep.summary();
			for w in &rep.warnings {
				log::info!("room import: {w}");
			}
			let mut m = format!("Імпортовано. {summary}");
			for w in rep.warnings.iter().take(3) {
				m += &format!(" • {w}");
			}
			room::add_imported(rep.items);
			m
		}
	}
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
		let add_checkbox = |mp: &mut MacroParams, text: &str, checked: bool, task: fn(bool) -> Task| -> anyhow::Result<()> {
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
		add_checkbox(mp, "Показувати кімнату (є й у меню «Кімната» на годиннику)", data.show_all, Task::ShowAll)?;
		add_checkbox(mp, "Легка вібрація, коли рука майже торкається", data.haptics, Task::Haptics)?;
		add_checkbox(mp, "Прямі кути (стіни по кутах: кут до 90°, довжина до 1 см)", data.ortho, Task::Ortho)?;

		let add_slider = |mp: &mut MacroParams, text: &str, v: f32, min: f32, max: f32, task: fn(f32) -> Task| -> anyhow::Result<()> {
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

		// where the first touch of a new box is: bottom / centre / top of the thing
		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			"Річ малюється двома дотиками, висота йде просто за рукою (хоч у повітрі, без підлоги). «Якір» — від якої точки предмета ти тягнеш: Низ, Центр чи Верх. «Змінити» в рядку речі — тягнути грані ручками; «Готово» — вийти зі зміни.".to_string(),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;
		let anchor_id = {
			let (w, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Row,
					flex_wrap: wgui::taffy::FlexWrap::Wrap,
					gap: wgui::taffy::prelude::length(6.0_f32),
					..Default::default()
				},
			)?;
			w.id
		};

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

		// walls by touching real corners: a closed room with shared corners
		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			"Стіни по кутах: торкнись контролером справжнього кута кімнати й натисни тригер — так кожен кут. Торкнись першого кута (або «Замкнути») — кімната замкнеться. Тримач біля кута переносить його, обидві стіни рухаються. «Висота»: торкнись стелі тригером.".to_string(),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;
		{
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", "Стіни по кутах");
			p.insert("tooltip", "Торкатися кутів кімнати контролером");
			p.insert_str("icon", "@/dashboard/room-wall.svg".to_string());
			mp.parser_state
				.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Chain(RoomAction::ChainStart));
					Ok(())
				}
			}));
		}
		let chain_row = {
			let (w, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Row,
					flex_wrap: wgui::taffy::FlexWrap::Wrap,
					gap: wgui::taffy::prelude::length(6.0_f32),
					..Default::default()
				},
			)?;
			w.id
		};
		for (text, tip, act) in [
			("Замкнути", "З'єднати останній кут із першим", RoomAction::ChainClose),
			("Скасувати", "Скасувати останню дію", RoomAction::ChainUndo),
			("Повторити", "Повернути скасоване", RoomAction::ChainRedo),
			("Висота", "Торкнись стелі тригером — висота всіх стін ланцюга", RoomAction::ChainHeight),
			("Стоп", "Вийти з режиму «Стіни по кутах»", RoomAction::ChainStop),
		] {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert("tooltip", tip);
			mp.parser_state
				.instantiate_template(mp.doc_params, "RoomNudgeButton", mp.layout, chain_row, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Chain(act.clone()));
					Ok(())
				}
			}));
		}

		// the whole room: back to its place, and the copy from before the last drawing
		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			"Кімната з'їхала? «Повернути на місце»: торкнись тригером двох справжніх кутів стін, далеких один від одного. Перед кожним малюванням програма сама робить копію кімнати.".to_string(),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;
		let place_row = {
			let (w, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Row,
					flex_wrap: wgui::taffy::FlexWrap::Wrap,
					gap: wgui::taffy::prelude::length(6.0_f32),
					..Default::default()
				},
			)?;
			w.id
		};
		for (text, tip, act) in [
			("Повернути на місце", "Торкнутися двох кутів стін", RoomAction::Align),
			("Скасувати повернення", "Кімната стане там, де була", RoomAction::AlignUndo),
			("Попередня копія", "Кімната, як перед останнім малюванням", RoomAction::RestoreCopy),
		] {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert("tooltip", tip);
			mp.parser_state
				.instantiate_template(mp.doc_params, "RoomNudgeButton", mp.layout, place_row, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Chain(act.clone()));
					Ok(())
				}
			}));
		}

		// import of a room made in RUBY's program (the file is put by hand into the config folder)
		let mut hint = TemplateParams::new();
		hint.insert_str(
			"text",
			format!(
				"Кімната з програми RUBY: поклади її room.json у {} і натисни «Імпорт з RUBY». Повторний імпорт замінює попередній. Далі збіжи з справжньою кімнатою кнопками зсуву й повороту (X — вправо, Z — до тебе; поворот навколо центру імпортованого).",
				room_import_path().display()
			),
		);
		mp.parser_state
			.instantiate_template(mp.doc_params, "HintText", mp.layout, c, hint)?;
		for (text, icon, task) in [
			("Імпорт з RUBY", "@/dashboard/room-wall.svg", Task::Import),
			("Прибрати імпортоване", "@/dashboard/close.svg", Task::RemoveImported),
		] {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert("tooltip", "Лише для речей, що прийшли з RUBY");
			p.insert_str("icon", icon.to_string());
			mp.parser_state
				.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(task.clone());
					Ok(())
				}
			}));
		}
		let nudge_row = {
			let (w, _) = mp.layout.add_child(
				c,
				wgui::widget::div::WidgetDiv::create(),
				wgui::taffy::Style {
					flex_direction: wgui::taffy::FlexDirection::Row,
					flex_wrap: wgui::taffy::FlexWrap::Wrap,
					gap: wgui::taffy::prelude::length(6.0_f32),
					..Default::default()
				},
			)?;
			w.id
		};
		for (text, dx, dz, dyaw) in NUDGES {
			let id = format!("{}", mp.idx);
			mp.idx += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", text);
			p.insert("tooltip", "Рухає лише імпортоване");
			mp.parser_state
				.instantiate_template(mp.doc_params, "RoomNudgeButton", mp.layout, nudge_row, p)?;
			mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = tasks.clone();
				move |_c, _e| {
					tasks.push(Task::Shift(dx, dz, dyaw));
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
		let mut me = State { tasks, list_id, anchor_id, seen_version: room::version(), status: String::new(), names, folder_names: Rc::default(), selected: HashSet::new(), moving: None, style_target: None, last_hint: String::new() };
		me.fill_anchor(mp.layout, mp.parser_state, mp.doc_params)?;
		me.fill(mp.layout, mp.parser_state, mp.doc_params)?;
		Ok(me)
	}

	/// «Якір: Низ / Центр / Верх» (the chosen one is marked) and «Готово»
	fn fill_anchor(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams) -> anyhow::Result<()> {
		let cur = room::snapshot().next_anchor;
		let mut n = 0;
		for a in Anchor::ALL {
			let id = format!("room_anchor_{n}");
			n += 1;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("text", format!("{}{}", if a == cur { "● Якір: " } else { "Якір: " }, a.title()));
			p.insert("tooltip", "Від якої точки предмета тягнути нову річ");
			parser_state.instantiate_template(doc_params, "RoomNudgeButton", layout, self.anchor_id, p)?;
			parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
				let tasks = self.tasks.clone();
				move |_c, _e| {
					tasks.push(Task::NextAnchor(a));
					Ok(())
				}
			}));
		}
		let mut p = TemplateParams::new();
		p.insert("id", "room_edit_done");
		p.insert("text", "Готово");
		p.insert("tooltip", "Вийти зі зміни коробки ручками");
		parser_state.instantiate_template(doc_params, "RoomNudgeButton", layout, self.anchor_id, p)?;
		parser_state.fetch_component_as::<ComponentButton>("room_edit_done")?.on_click(Rc::new({
			let tasks = self.tasks.clone();
			move |_c, _e| {
				tasks.push(Task::Chain(RoomAction::EditDone));
				Ok(())
			}
		}));
		Ok(())
	}

	fn fill(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams) -> anyhow::Result<()> {
		self.names.borrow_mut().clear();
		self.folder_names.borrow_mut().clear();
		let data = room::snapshot();
		// things that were deleted since are no longer chosen
		let alive: HashSet<u32> = data.items.iter().map(|i| i.id).collect();
		self.selected.retain(|i| alive.contains(i));
		if let Some(MoveSrc::Item(id)) = self.moving
			&& !alive.contains(&id)
		{
			self.moving = None;
		}
		match self.style_target {
			Some(StyleTarget::Item(id)) if !alive.contains(&id) => self.style_target = None,
			Some(StyleTarget::Folder(f)) if !data.folders.iter().any(|x| x.id == f) => self.style_target = None,
			Some(StyleTarget::Selected) if self.selected.is_empty() => self.style_target = None,
			_ => {}
		}
		self.last_hint = room::chain_hint();
		if !self.last_hint.is_empty() {
			let mut p = TemplateParams::new();
			p.insert_str("text", format!("Підказка: {}", self.last_hint));
			parser_state.instantiate_template(doc_params, "HintText", layout, self.list_id, p)?;
		}
		if !self.status.is_empty() {
			let mut p = TemplateParams::new();
			p.insert_str("text", self.status.clone());
			parser_state.instantiate_template(doc_params, "HintText", layout, self.list_id, p)?;
		}
		self.fill_toolbar(layout, parser_state, doc_params, &data)?;

		for f in room_style::folders_sorted(&data.folders) {
			self.fill_folder(layout, parser_state, doc_params, f, &data)?;
			if self.style_target == Some(StyleTarget::Folder(f.id)) {
				self.fill_style_panel(layout, parser_state, doc_params, self.list_id, &data, &format!("Вигляд папки «{}»", f.name))?;
			}
			if f.open {
				let group = add_flow(layout, self.list_id, 24.0)?;
				for it in room_style::items_in(&data.items, Some(f.id)) {
					self.fill_item(layout, parser_state, doc_params, group, it, &data)?;
				}
			}
		}
		let root_items = room_style::items_in(&data.items, None);
		if !data.folders.is_empty() && !root_items.is_empty() {
			let mut p = TemplateParams::new();
			p.insert_str("text", "Без папки".to_string());
			parser_state.instantiate_template(doc_params, "HintText", layout, self.list_id, p)?;
		}
		for it in root_items {
			self.fill_item(layout, parser_state, doc_params, self.list_id, it, &data)?;
		}
		Ok(())
	}

	/// the buttons over the list: new folder, the chosen things, moving
	fn fill_toolbar(&mut self, layout: &mut Layout, ps: &mut ParserState, dp: &ParseDocumentParams, data: &room::RoomData) -> anyhow::Result<()> {
		let row = add_wrap_row(layout, self.list_id)?;
		let n = self.selected.len();
		let mut buttons: Vec<(String, &str, Task)> = vec![
			("Нова папка".into(), "Створити порожню папку", Task::NewFolder),
			(format!("Вибрані ({n}) → у папку…"), "Потім натисни «Сюди» на папці", Task::StartMove(MoveSrc::Selected)),
			(format!("Вибрані ({n}): вигляд"), "Один вигляд для всіх вибраних речей", Task::StyleOpen(StyleTarget::Selected)),
			("Вибрати всі".into(), "Позначити всі речі", Task::SelectAll),
			("Зняти вибір".into(), "Прибрати всі позначки", Task::SelectClear),
		];
		if self.moving.is_some() {
			buttons.push(("Винести на верх".into(), "Покласти поза папками", Task::MoveHere(None)));
			buttons.push(("Скасувати".into(), "Не переносити", Task::CancelMove));
		}
		for (n_btn, (text, tip, task)) in buttons.into_iter().enumerate() {
			let id = format!("room_tb_{n_btn}");
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("text", text);
			p.insert("tooltip", tip);
			ps.instantiate_template(dp, "RoomNudgeButton", layout, row, p)?;
			on_click(ps, &id, &self.tasks, task)?;
		}
		if self.moving.is_some() {
			let mut p = TemplateParams::new();
			p.insert_str("text", "Тепер натисни «Сюди» на потрібній папці.".to_string());
			ps.instantiate_template(dp, "HintText", layout, self.list_id, p)?;
		}
		if self.style_target == Some(StyleTarget::Selected) {
			self.fill_style_panel(layout, ps, dp, self.list_id, data, &format!("Вигляд вибраних речей ({n})"))?;
		}
		Ok(())
	}

	fn fill_folder(&mut self, layout: &mut Layout, ps: &mut ParserState, dp: &ParseDocumentParams, f: &room_style::Folder, data: &room::RoomData) -> anyhow::Result<()> {
		let id = format!("room_f{}", f.id);
		let fid = f.id;
		let count = data.items.iter().filter(|i| i.folder == Some(fid)).count();
		let mut p = TemplateParams::new();
		p.insert("id", &id);
		p.insert("name", &f.name);
		p.insert("mark", if f.open { "▾" } else { "▸" });
		p.insert_str("count", format!("речей: {count}"));
		p.insert("checked", if f.enabled { "1" } else { "0" });
		p.insert("border", if f.enabled { "primary" } else { "outline" });
		p.insert_rc("brightness", f.brightness.to_string().into());
		p.insert("style_text", if f.style.is_some() { "Вигляд ●" } else { "Вигляд" });
		ps.instantiate_template(dp, "RoomFolderRow", layout, self.list_id, p)?;
		let t = &self.tasks;
		on_click(ps, &format!("{id}_fold"), t, Task::FolderOpen(fid))?;
		on_click(ps, &format!("{id}_up"), t, Task::FolderMove(fid, -1))?;
		on_click(ps, &format!("{id}_dn"), t, Task::FolderMove(fid, 1))?;
		on_click(ps, &format!("{id}_style"), t, Task::StyleOpen(StyleTarget::Folder(fid)))?;
		on_click(ps, &format!("{id}_selall"), t, Task::FolderSelectAll(fid))?;
		on_click(ps, &format!("{id}_del"), t, Task::FolderDelete(fid, false))?;
		on_click(ps, &format!("{id}_delall"), t, Task::FolderDelete(fid, true))?;
		ps.fetch_component_as::<ComponentCheckbox>(&format!("{id}_on"))?.on_toggle(Box::new({
			let tasks = t.clone();
			move |_c, e| {
				tasks.push(Task::FolderEnabled(fid, e.checked));
				Ok(())
			}
		}));
		ps.fetch_component_as::<ComponentSlider>(&format!("{id}_br"))?.on_value_changed(Box::new({
			let tasks = t.clone();
			move |_c, e| tasks.push(Task::FolderBrightness(fid, e.value))
		}));
		let eb = ps.fetch_component_as::<ComponentEditBox>(&format!("{id}_name"))?;
		self.folder_names.borrow_mut().push((fid, eb));
		if self.moving.is_some() {
			// the target of the move
			let top = ps.get_widget_id(&format!("{id}_top"))?;
			let here = format!("{id}_here");
			let mut p = TemplateParams::new();
			p.insert("id", &here);
			p.insert("text", "Сюди");
			p.insert("tooltip", "Покласти сюди");
			ps.instantiate_template(dp, "RoomNudgeButton", layout, top, p)?;
			on_click(ps, &here, t, Task::MoveHere(Some(fid)))?;
		}
		Ok(())
	}

	fn fill_item(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams, parent: WidgetID, it: &room::RoomItem, data: &room::RoomData) -> anyhow::Result<()> {
		let id = format!("room_{}", it.id);
		let mut p = TemplateParams::new();
		p.insert("id", &id);
		p.insert("name", &it.name);
		p.insert_str("icon", format!("@/dashboard/room-{}.svg", it.icon));
		p.insert("checked", if it.enabled { "1" } else { "0" });
		p.insert("sel", if self.selected.contains(&it.id) { "1" } else { "0" });
		p.insert("border", if it.enabled { "primary" } else { "outline" });
		p.insert_rc("opacity", it.opacity.to_string().into());
		p.insert_rc("distance", it.distance.to_string().into());
		p.insert_str("anchor", format!("Якір: {}", it.anchor.title()));
		p.insert("style_text", if it.style.is_some() { "Вигляд ●" } else { "Вигляд" });
		parser_state.instantiate_template(doc_params, "RoomRow", layout, parent, p)?;

		let tid = it.id;
		let tasks = self.tasks.clone();
		let t = &tasks;
		on_click(parser_state, &format!("{id}_icon"), t, Task::NextIcon(tid))?;
		on_click(parser_state, &format!("{id}_redraw"), t, Task::Redraw(tid))?;
		on_click(parser_state, &format!("{id}_edit"), t, Task::Edit(tid))?;
		on_click(parser_state, &format!("{id}_anchor"), t, Task::ItemAnchor(tid))?;
		on_click(parser_state, &format!("{id}_del"), t, Task::Delete(tid))?;
		on_click(parser_state, &format!("{id}_up"), t, Task::ItemMove(tid, -1))?;
		on_click(parser_state, &format!("{id}_dn"), t, Task::ItemMove(tid, 1))?;
		on_click(parser_state, &format!("{id}_tofolder"), t, Task::StartMove(MoveSrc::Item(tid)))?;
		on_click(parser_state, &format!("{id}_out"), t, Task::MoveItemOut(tid))?;
		on_click(parser_state, &format!("{id}_style"), t, Task::StyleOpen(StyleTarget::Item(tid)))?;
		parser_state.fetch_component_as::<ComponentCheckbox>(&format!("{id}_on"))?.on_toggle(Box::new({
			let tasks = tasks.clone();
			move |_c, e| {
				tasks.push(Task::Enabled(tid, e.checked));
				Ok(())
			}
		}));
		parser_state.fetch_component_as::<ComponentCheckbox>(&format!("{id}_sel"))?.on_toggle(Box::new({
			let tasks = tasks.clone();
			move |_c, e| {
				tasks.push(Task::Select(tid, e.checked));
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
		if self.style_target == Some(StyleTarget::Item(tid)) {
			self.fill_style_panel(layout, parser_state, doc_params, parent, data, &format!("Вигляд: {}", it.name))?;
		}
		Ok(())
	}

	/// The look editor (only one exists at a time: the ids are fixed)
	fn fill_style_panel(&mut self, layout: &mut Layout, ps: &mut ParserState, dp: &ParseDocumentParams, parent: WidgetID, data: &room::RoomData, title: &str) -> anyhow::Result<()> {
		let Some(target) = self.style_target else { return Ok(()) };
		let st = current_style(target, data, &self.selected);
		let mut p = TemplateParams::new();
		p.insert_str("title", title.to_string());
		p.insert_rc("line", st.line_px.to_string().into());
		p.insert_rc("cell", st.cell_m.to_string().into());
		p.insert_rc("glow", st.glow.to_string().into());
		p.insert_rc("fill", st.fill.to_string().into());
		ps.instantiate_template(dp, "RoomStylePanel", layout, parent, p)?;
		let t = self.tasks.clone();

		// colours: the theme colour and the presets
		let colors = ps.get_widget_id("room_sty_colors")?;
		let mut list: Vec<(String, Option<[f32; 3]>, String)> = vec![("Колір теми".to_string(), None, "#808080".to_string())];
		for (name, c) in PRESET_COLORS {
			list.push((name.to_string(), Some(c), hex(c)));
		}
		for (n, (name, c, hexs)) in list.into_iter().enumerate() {
			let id = format!("room_sty_c{n}");
			let on = st.color == c;
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("color", hexs);
			p.insert("border", if on { "#ffffff" } else { "outline" });
			p.insert("mark", if on { "●" } else if c.is_none() { "Т" } else { "" });
			p.insert_str("tooltip", name);
			ps.instantiate_template(dp, "RoomColorButton", layout, colors, p)?;
			on_click(ps, &id, &t, Task::StyleEdit(StyleEdit::Color(c)))?;
		}
		// patterns
		let pats = ps.get_widget_id("room_sty_patterns")?;
		for (n, pat) in Pattern::ALL.into_iter().enumerate() {
			let id = format!("room_sty_p{n}");
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert_str("text", format!("{}{}", if st.pattern == pat { "● " } else { "" }, pat.title()));
			p.insert("tooltip", "Як виглядає підсвічена частина");
			ps.instantiate_template(dp, "RoomNudgeButton", layout, pats, p)?;
			on_click(ps, &id, &t, Task::StyleEdit(StyleEdit::Pattern(pat)))?;
		}
		type Mk = fn(f32) -> StyleEdit;
		let sliders: [(&str, Mk); 4] = [
			("room_sty_line", StyleEdit::Line),
			("room_sty_cell", StyleEdit::Cell),
			("room_sty_glow", StyleEdit::Glow),
			("room_sty_fill", StyleEdit::Fill),
		];
		for (id, mk) in sliders {
			ps.fetch_component_as::<ComponentSlider>(id)?.on_value_changed(Box::new({
				let tasks = t.clone();
				move |_c, e| tasks.push(Task::StyleEdit(mk(e.value)))
			}));
		}
		on_click(ps, "room_sty_reset", &t, Task::StyleReset)?;
		on_click(ps, "room_sty_close", &t, Task::StyleClose)?;
		Ok(())
	}

	pub fn update(&mut self, layout: &mut Layout, parser_state: &mut ParserState, doc_params: &ParseDocumentParams) -> anyhow::Result<()> {
		let mut structural = false;
		let mut touched = false;
		let mut anchor_changed = false;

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

		// names typed into the folder boxes
		let typed: Vec<(u32, String)> = self.folder_names.borrow().iter().map(|(id, eb)| (*id, eb.get_text().clone())).collect();
		for (id, text) in typed {
			if snap.folders.iter().any(|f| f.id == id && f.name != text) {
				room::edit(|d| d.folders.iter_mut().filter(|f| f.id == id).for_each(|f| f.name = text.clone()));
				touched = true;
			}
		}

		for task in self.tasks.drain() {
			touched = true;
			match task {
				Task::NewFolder => {
					room::edit(|d| {
						let id = d.next_folder_id.max(d.folders.iter().map(|f| f.id + 1).max().unwrap_or(1));
						d.next_folder_id = id + 1;
						let order = d.folders.iter().map(|f| f.order + 1).max().unwrap_or(0);
						d.folders.push(room_style::Folder::new(id, &format!("Папка {id}"), order));
					});
					structural = true;
				}
				Task::FolderOpen(id) => {
					room::edit(|d| d.folders.iter_mut().filter(|f| f.id == id).for_each(|f| f.open = !f.open));
					structural = true;
				}
				Task::FolderEnabled(id, v) => {
					room::edit(|d| d.folders.iter_mut().filter(|f| f.id == id).for_each(|f| f.enabled = v));
					structural = true; // the frame colour changes
				}
				Task::FolderBrightness(id, v) => room::edit(|d| d.folders.iter_mut().filter(|f| f.id == id).for_each(|f| f.brightness = v.clamp(0.0, 1.0))),
				Task::FolderMove(id, delta) => {
					room::edit(|d| {
						room_style::normalize_order(&mut d.items, &mut d.folders);
						room_style::move_folder(&mut d.folders, id, delta);
					});
					structural = true;
				}
				Task::FolderDelete(id, with_items) => {
					room::edit(|d| {
						// derived chain walls cannot vanish one by one: they become ordinary walls first
						if with_items && d.items.iter().any(|i| i.folder == Some(id) && i.source.as_deref() == Some(room::SOURCE_CHAIN)) {
							room::detach_chain(d);
						}
						room_style::delete_folder(&mut d.items, &mut d.folders, id, with_items);
					});
					if self.style_target == Some(StyleTarget::Folder(id)) {
						self.style_target = None;
					}
					structural = true;
				}
				Task::FolderSelectAll(id) => {
					self.selected.extend(snap.items.iter().filter(|i| i.folder == Some(id)).map(|i| i.id));
					structural = true;
				}
				Task::ItemMove(id, delta) => {
					room::edit(|d| {
						room_style::normalize_order(&mut d.items, &mut d.folders);
						room_style::move_item(&mut d.items, id, delta);
					});
					structural = true;
				}
				Task::StartMove(src) => {
					if src == MoveSrc::Selected && self.selected.is_empty() {
						self.status = "Спершу познач речі кнопкою «Вибрати».".to_string();
					} else if snap.folders.is_empty() && src == MoveSrc::Selected {
						self.status = "Спершу створи папку: «Нова папка».".to_string();
					} else {
						self.moving = Some(src);
						self.status.clear();
					}
					structural = true;
				}
				Task::CancelMove => {
					self.moving = None;
					structural = true;
				}
				Task::MoveHere(folder) => {
					let ids: Vec<u32> = match self.moving.take() {
						Some(MoveSrc::Item(id)) => vec![id],
						Some(MoveSrc::Selected) => self.selected.iter().copied().collect(),
						None => Vec::new(),
					};
					room::edit(|d| {
						room_style::normalize_order(&mut d.items, &mut d.folders);
						let n = room_style::move_items_to_folder(&mut d.items, &d.folders, &ids, folder);
						room_style::normalize_order(&mut d.items, &mut d.folders);
						n
					});
					structural = true;
				}
				Task::MoveItemOut(id) => {
					room::edit(|d| {
						room_style::move_item_to_folder(&mut d.items, &d.folders, id, None);
						room_style::normalize_order(&mut d.items, &mut d.folders);
					});
					structural = true;
				}
				Task::Select(id, on) => {
					if on {
						self.selected.insert(id);
					} else {
						self.selected.remove(&id);
					}
					structural = true; // the counters on the buttons
				}
				Task::SelectClear => {
					self.selected.clear();
					structural = true;
				}
				Task::SelectAll => {
					self.selected.extend(snap.items.iter().map(|i| i.id));
					structural = true;
				}
				Task::StyleOpen(t) => {
					if t == StyleTarget::Selected && self.selected.is_empty() {
						self.status = "Спершу познач речі кнопкою «Вибрати».".to_string();
					} else {
						self.style_target = if self.style_target == Some(t) { None } else { Some(t) };
					}
					structural = true;
				}
				Task::StyleClose => {
					self.style_target = None;
					structural = true;
				}
				Task::StyleReset => {
					if let Some(t) = self.style_target {
						let ids: Vec<u32> = self.selected.iter().copied().collect();
						room::edit(|d| match t {
							StyleTarget::Item(id) => {
								room_style::set_style_many(&mut d.items, &[id], None);
							}
							StyleTarget::Folder(fid) => d.folders.iter_mut().filter(|f| f.id == fid).for_each(|f| f.style = None),
							StyleTarget::Selected => {
								room_style::set_style_many(&mut d.items, &ids, None);
							}
						});
						structural = true;
					}
				}
				Task::StyleEdit(e) => {
					if let Some(t) = self.style_target {
						let mut st = current_style(t, &room::snapshot(), &self.selected);
						match e {
							StyleEdit::Color(c) => st.color = c,
							StyleEdit::Pattern(p) => st.pattern = p,
							StyleEdit::Line(v) => st.line_px = v,
							StyleEdit::Cell(v) => st.cell_m = v,
							StyleEdit::Glow(v) => st.glow = v,
							StyleEdit::Fill(v) => st.fill = v,
						}
						let st = st.clamped();
						let ids: Vec<u32> = self.selected.iter().copied().collect();
						room::edit(|d| match t {
							StyleTarget::Item(id) => {
								room_style::set_style_many(&mut d.items, &[id], Some(st));
							}
							StyleTarget::Folder(fid) => d.folders.iter_mut().filter(|f| f.id == fid).for_each(|f| f.style = Some(st)),
							StyleTarget::Selected => {
								room_style::set_style_many(&mut d.items, &ids, Some(st));
							}
						});
						// buttons show the chosen colour / pattern; sliders keep the finger on them (no rebuild)
						if matches!(e, StyleEdit::Color(_) | StyleEdit::Pattern(_)) {
							structural = true;
						}
					}
				}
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
					room::edit(|d| {
						// a wall of the corner chain is derived: the chain walls become ordinary ones first
						if d.items.iter().any(|i| i.id == id && i.source.as_deref() == Some(room::SOURCE_CHAIN)) {
							room::detach_chain(d);
						}
						d.items.retain(|i| i.id != id);
					});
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
								.filter(|n| {
									if wlx_common::room_things::is_opening_icon(&i.icon) {
										*n == i.icon
									} else {
										(i.kind == RoomKind::Wall) == (*n == "wall") && !wlx_common::room_things::is_opening_icon(n)
									}
								})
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
				Task::Edit(id) => room::set_action(RoomAction::EditBox(id)),
				Task::ItemAnchor(id) => {
					room::edit(|d| d.items.iter_mut().filter(|i| i.id == id).for_each(|i| i.anchor = i.anchor.next()));
					structural = true;
				}
				Task::NextAnchor(a) => {
					room::edit(|d| d.next_anchor = a);
					anchor_changed = true;
				}
				Task::ShowAll(v) => room::edit(|d| d.show_all = v),
				Task::DefaultDistance(v) => room::edit(|d| d.default_distance = v),
				Task::WallHeight(v) => room::edit(|d| d.wall_height = v),
				Task::Haptics(v) => room::edit(|d| d.haptics = v),
				Task::Ortho(v) => room::edit(|d| d.ortho = v),
				Task::Chain(a) => room::set_action(a),
				Task::Import => {
					self.status = import_from_file();
					structural = true;
				}
				Task::RemoveImported => {
					let n = room::remove_imported();
					self.status = format!("Прибрано імпортованого: {n}");
					structural = true;
				}
				Task::Shift(dx, dz, deg) => {
					let n = room::shift_imported(dx, dz, deg.to_radians());
					self.status = if n == 0 { "Немає імпортованого, що рухати.".to_string() } else { format!("Зсунуто речей: {n}") };
					structural = true;
				}
			}
		}

		let v = room::version();
		if room::chain_hint() != self.last_hint {
			structural = true;
		}
		if touched {
			// our own edits do not need a rebuild unless the list itself changed
			self.seen_version = v;
		} else if v != self.seen_version {
			// something was added or changed in VR
			self.seen_version = v;
			structural = true;
		}
		if anchor_changed {
			layout.remove_children(self.anchor_id);
			self.fill_anchor(layout, parser_state, doc_params)?;
		}
		if structural {
			layout.remove_children(self.list_id);
			self.fill(layout, parser_state, doc_params)?;
		}
		Ok(())
	}
}

fn on_click(ps: &mut ParserState, id: &str, tasks: &Tasks<Task>, task: Task) -> anyhow::Result<()> {
	ps.fetch_component_as::<ComponentButton>(id)?.on_click(Rc::new({
		let tasks = tasks.clone();
		move |_c, _e| {
			tasks.push(task.clone());
			Ok(())
		}
	}));
	Ok(())
}

/// "#rrggbb" of a colour (for the buttons)
fn hex(c: [f32; 3]) -> String {
	let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
	format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

/// a column box for a group of rows, indented by `left` pixels
fn add_flow(layout: &mut Layout, parent: WidgetID, left: f32) -> anyhow::Result<WidgetID> {
	use wgui::taffy::prelude::{auto, length, percent};
	let (w, _) = layout.add_child(
		parent,
		wgui::widget::div::WidgetDiv::create(),
		wgui::taffy::Style {
			flex_direction: wgui::taffy::FlexDirection::Column,
			gap: length(8.0_f32),
			padding: wgui::taffy::Rect { left: length(left), right: length(0.0), top: length(0.0), bottom: length(0.0) },
			size: wgui::taffy::Size { width: percent(1.0), height: auto() },
			..Default::default()
		},
	)?;
	Ok(w.id)
}

fn add_wrap_row(layout: &mut Layout, parent: WidgetID) -> anyhow::Result<WidgetID> {
	let (w, _) = layout.add_child(
		parent,
		wgui::widget::div::WidgetDiv::create(),
		wgui::taffy::Style {
			flex_direction: wgui::taffy::FlexDirection::Row,
			flex_wrap: wgui::taffy::FlexWrap::Wrap,
			gap: wgui::taffy::prelude::length(6.0_f32),
			..Default::default()
		},
	)?;
	Ok(w.id)
}

/// the look the editor starts from: the effective look of the item, the own look of a folder, the first chosen thing
fn current_style(target: StyleTarget, data: &room::RoomData, selected: &HashSet<u32>) -> Style {
	match target {
		StyleTarget::Item(id) => data.items.iter().find(|i| i.id == id).map(|i| room::effective_style(i, &data.folders)).unwrap_or_default(),
		StyleTarget::Folder(fid) => data.folders.iter().find(|f| f.id == fid).and_then(|f| f.style).unwrap_or_default(),
		StyleTarget::Selected => data
			.items
			.iter()
			.find(|i| selected.contains(&i.id))
			.map(|i| room::effective_style(i, &data.folders))
			.unwrap_or_default(),
	}
}

#[allow(dead_code)]
fn _t(i: &str) -> &'static str {
	icon_title(i)
}
