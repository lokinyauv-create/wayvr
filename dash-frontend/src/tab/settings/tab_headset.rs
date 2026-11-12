//! "Шолом": refresh rate and picture resolution of the Monado runtime (like SteamVR's video settings).
//! Monado reads these when it starts, so they are written to a systemd drop-in of `monado.service`
//! and take effect after "Apply and restart VR".

use std::{path::PathBuf, process::Command, rc::Rc};

use wgui::{
	components::{button::ComponentButton, slider::ComponentSlider},
	i18n::Translation,
	widget::label::WidgetLabel,
	layout::WidgetID,
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
};

use crate::tab::settings::macros::{MacroParams, options_category_text};

/// (label, value of XRT_COMPOSITOR_DESIRED_MODE): the modes of the Valve Index as Monado lists them
const RATES: &[(&str, i32)] = &[("80 Гц", 3), ("90 Гц", 0), ("120 Гц", 2), ("144 Гц", 1)];
/// Monado's 100% is the panel's own resolution (1440x1600 per eye); SteamVR's 100% for the Index
/// already is 1.4 times that (2016x2240), so Monado 140% is the same picture as SteamVR 100%.
const MONADO_PER_STEAMVR: f32 = 1.4;
const PANEL_W: f32 = 1440.0;
const PANEL_H: f32 = 1600.0;

/// "100% (як у SteamVR): 2016×2240 на око"
fn scale_text(steamvr_percent: i32) -> String {
	let monado = steamvr_percent as f32 * MONADO_PER_STEAMVR / 100.0;
	format!(
		"{steamvr_percent}%  →  {}×{} на око",
		(PANEL_W * monado).round() as i32,
		(PANEL_H * monado).round() as i32
	)
}

fn dropin_path() -> PathBuf {
	let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
	home.join(".config/systemd/user/monado.service.d/headset.conf")
}

#[derive(Clone, Copy)]
struct Choice {
	mode: i32,
	scale: i32,
}

impl Choice {
	fn load() -> Self {
		let mut c = Choice { mode: 1, scale: 140 };
		if let Ok(text) = std::fs::read_to_string(dropin_path()) {
			for line in text.lines() {
				let line = line.trim().trim_start_matches("Environment=");
				if let Some(v) = line.strip_prefix("XRT_COMPOSITOR_DESIRED_MODE=") {
					c.mode = v.parse().unwrap_or(c.mode);
				}
				if let Some(v) = line.strip_prefix("XRT_COMPOSITOR_SCALE_PERCENTAGE=") {
					c.scale = v.parse().unwrap_or(c.scale);
				}
			}
		}
		c
	}

	fn save(&self) {
		let path = dropin_path();
		if let Some(dir) = path.parent() {
			let _ = std::fs::create_dir_all(dir);
		}
		let text = format!(
			"[Service]\nEnvironment=XRT_COMPOSITOR_DESIRED_MODE={}\nEnvironment=XRT_COMPOSITOR_SCALE_PERCENTAGE={}\n",
			self.mode, self.scale
		);
		if let Err(e) = std::fs::write(&path, text) {
			log::error!("Headset settings: cannot write {}: {e}", path.display());
		}
	}
}

#[derive(Clone)]
enum Task {
	SetMode(i32),
	/// slider, in SteamVR percent
	SetScale(i32),
	Apply,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	choice: Choice,
	pending_apply: bool,
}

impl State {
	pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<State> {
		let c = options_category_text(mp, id_parent, "Шолом", "@/dashboard/vr.svg")?;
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
		let choice = Choice::load();
		fill(mp.layout, mp.parser_state, mp.doc_params, root_id, &tasks, choice, false)?;
		Ok(State { tasks, root_id, choice, pending_apply: false })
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
				Task::SetMode(m) => {
					self.choice.mode = m;
					self.choice.save();
					self.pending_apply = false;
				}
				Task::SetScale(percent) => {
					self.choice.scale = (percent as f32 * MONADO_PER_STEAMVR).round() as i32;
					self.choice.save();
					self.pending_apply = false;
					// only the text beside the slider changes: rebuilding would drop the slider being dragged
					if let Ok(id) = parser_state.get_widget_id("headset_scale_label") {
						let mut globals = layout.state.globals.get();
						if let Ok(mut label) = layout.state.widgets.cast_as::<WidgetLabel>(id) {
							label.set_text_simple(&mut globals, Translation::from_raw_text(&scale_text(percent)));
						}
					}
					layout.mark_redraw();
					continue;
				}
				Task::Apply => {
					if self.pending_apply {
						// restarts the VR session (the running game is closed by it)
						// detached from WayVR's own service, which the restart stops
						let _ = Command::new("systemd-run")
							.args([
								"--user", "--collect", "--no-block", "sh", "-c",
								"systemctl --user daemon-reload; ~/.local/bin/vr-start restart",
							])
							.spawn();
						self.pending_apply = false;
					} else {
						self.pending_apply = true;
					}
				}
			}
			changed = true;
		}
		if changed {
			layout.remove_children(self.root_id);
			fill(layout, parser_state, doc_params, self.root_id, &self.tasks, self.choice, self.pending_apply)?;
		}
		Ok(())
	}
}

fn choice_button(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	parent: WidgetID,
	id: &str,
	text: &str,
	selected: bool,
	tasks: &Tasks<Task>,
	task: Task,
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

fn row(layout: &mut wgui::layout::Layout, parent: WidgetID) -> anyhow::Result<WidgetID> {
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

fn fill(
	layout: &mut wgui::layout::Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	tasks: &Tasks<Task>,
	choice: Choice,
	pending_apply: bool,
) -> anyhow::Result<()> {
	let mut hint = TemplateParams::new();
	hint.insert(
		"text",
		"Частота і роздільність (як у SteamVR). Вищі значення краще виглядають, але потребують потужнішої відеокарти: якщо FPS нижче частоти шолома, картинка тремтить. Зміна діє після перезапуску VR.",
	);
	parser_state.instantiate_template(doc_params, "HintText", layout, root, hint)?;

	let mut title = TemplateParams::new();
	title.insert("text", "Частота шолома");
	parser_state.instantiate_template(doc_params, "HintText", layout, root, title)?;
	let rates = row(layout, root)?;
	for (i, (label, mode)) in RATES.iter().enumerate() {
		choice_button(
			layout, parser_state, doc_params, rates, &format!("headset_rate_{i}"), label,
			choice.mode == *mode, tasks, Task::SetMode(*mode),
		)?;
	}

	let mut title = TemplateParams::new();
	title.insert("text", "Роздільність картинки: шкала як у SteamVR (100% = 140% у Monado). Вище — чіткіше, але важче для відеокарти");
	parser_state.instantiate_template(doc_params, "HintText", layout, root, title)?;
	let steamvr_percent = (choice.scale as f32 / MONADO_PER_STEAMVR).round() as i32;
	let mut sp = TemplateParams::new();
	sp.insert("id", "headset_scale");
	sp.insert("min", "50");
	sp.insert("max", "200");
	sp.insert("step", "5");
	sp.insert_str("value", steamvr_percent.to_string());
	sp.insert_str("text", scale_text(steamvr_percent));
	parser_state.instantiate_template(doc_params, "HeadsetSlider", layout, root, sp)?;
	parser_state
		.fetch_component_as::<ComponentSlider>("headset_scale")?
		.on_value_changed(Box::new({
			let tasks = tasks.clone();
			move |_common, e| {
				tasks.push(Task::SetScale(e.value.round() as i32));
			}
		}));

	choice_button(
		layout, parser_state, doc_params, root, "headset_apply",
		if pending_apply { "Точно? Гра закриється. Натисни ще раз" } else { "Застосувати і перезапустити VR" },
		pending_apply, tasks, Task::Apply,
	)?;
	Ok(())
}
