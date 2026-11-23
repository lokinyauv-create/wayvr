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

/// monado-ctl of the hotplug build when installed, else the system one
fn monado_ctl() -> PathBuf {
	let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
	let own = home.join(".local/opt/monado-hotplug/bin/monado-ctl");
	if own.is_file() { own } else { PathBuf::from("monado-ctl") }
}

/// current headset brightness in percent (SteamVR's slider: 0..150)
fn read_brightness() -> i32 {
	Command::new(monado_ctl())
		.arg("--get-brightness")
		.output()
		.ok()
		.and_then(|o| String::from_utf8_lossy(&o.stdout).lines().last()?.trim().trim_end_matches('%').parse().ok())
		.unwrap_or(100)
}

fn set_brightness(percent: i32) {
	let _ = Command::new(monado_ctl())
		.arg("--set-brightness")
		.arg(format!("{percent}%"))
		.stdout(std::process::Stdio::null())
		.stderr(std::process::Stdio::null())
		.spawn()
		.map(|mut c| std::thread::spawn(move || { let _ = c.wait(); }));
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

/// Idle power-off of controllers and trackers (like SteamVR's power settings). WayVR's own timer
/// re-reads this file every few seconds, so changes need no restart. Seconds, 0 = never.
fn idle_text(minutes: i32) -> String {
	if minutes == 0 { "ніколи".to_string() } else { format!("{minutes} хв") }
}

fn idle_conf_path() -> PathBuf {
	let base = std::env::var_os("XDG_CONFIG_HOME")
		.map(PathBuf::from)
		.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
	base.join("wayvr/idle-poweroff.conf")
}

fn idle_get(key: &str, default: i32) -> i32 {
	std::fs::read_to_string(idle_conf_path())
		.ok()
		.and_then(|t| {
			t.lines()
				.filter_map(|l| l.split_once('='))
				.filter(|(k, _)| k.trim() == key)
				.last()
				.and_then(|(_, v)| v.trim().parse().ok())
		})
		.unwrap_or(default)
}

fn idle_set(key: &str, value: i32) {
	let path = idle_conf_path();
	if let Some(dir) = path.parent() {
		let _ = std::fs::create_dir_all(dir);
	}
	let old = std::fs::read_to_string(&path).unwrap_or_default();
	let mut out: Vec<String> = old
		.lines()
		.filter(|l| l.split_once('=').map(|(k, _)| k.trim() != key).unwrap_or(true))
		.map(|l| l.to_string())
		.collect();
	out.push(format!("{key}={value}"));
	if let Err(e) = std::fs::write(&path, out.join("\n") + "\n") {
		log::error!("Idle power-off: cannot write {}: {e}", path.display());
	}
}

#[derive(Clone)]
enum Task {
	/// minutes, 0 = never
	SetIdleControllers(i32),
	SetIdleTrackers(i32),
	SetMode(i32),
	/// slider, in SteamVR percent
	SetScale(i32),
	/// brightness slider, percent (applied at once, no restart)
	SetBrightness(i32),
	Apply,
}

pub struct State {
	tasks: Tasks<Task>,
	root_id: WidgetID,
	choice: Choice,
	pending_apply: bool,
	brightness: i32,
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
		let brightness = read_brightness();
		fill(mp.layout, mp.parser_state, mp.doc_params, root_id, &tasks, choice, false, brightness)?;
		Ok(State { tasks, root_id, choice, pending_apply: false, brightness })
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
				Task::SetIdleControllers(v) | Task::SetIdleTrackers(v) => {
					let (key, label) = if matches!(task, Task::SetIdleControllers(_)) {
						("controllers", "idle_controllers_label")
					} else {
						("trackers", "idle_trackers_label")
					};
					idle_set(key, v * 60);
					if let Ok(id) = parser_state.get_widget_id(label) {
						let mut globals = layout.state.globals.get();
						if let Ok(mut l) = layout.state.widgets.cast_as::<WidgetLabel>(id) {
							l.set_text_simple(&mut globals, Translation::from_raw_text(&idle_text(v)));
						}
					}
					layout.mark_redraw();
					continue;
				}
				Task::SetMode(m) => {
					self.choice.mode = m;
					self.choice.save();
					self.pending_apply = false;
				}
				Task::SetBrightness(percent) => {
					self.brightness = percent;
					set_brightness(percent);
					if let Ok(id) = parser_state.get_widget_id("headset_brightness_label") {
						let mut globals = layout.state.globals.get();
						if let Ok(mut label) = layout.state.widgets.cast_as::<WidgetLabel>(id) {
							label.set_text_simple(&mut globals, Translation::from_raw_text(&format!("{percent}%")));
						}
					}
					layout.mark_redraw();
					continue;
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
			fill(layout, parser_state, doc_params, self.root_id, &self.tasks, self.choice, self.pending_apply, self.brightness)?;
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
	brightness: i32,
) -> anyhow::Result<()> {
	let mut hint = TemplateParams::new();
	hint.insert(
		"text",
		"Частота і роздільність (як у SteamVR). Вищі значення краще виглядають, але потребують потужнішої відеокарти: якщо FPS нижче частоти шолома, картинка тремтить. Зміна діє після перезапуску VR.",
	);
	parser_state.instantiate_template(doc_params, "HintText", layout, root, hint)?;

	let mut title = TemplateParams::new();
	title.insert("text", "Яскравість екранів шолома (як у SteamVR: 100% = стандарт, до 150%). Діє одразу");
	parser_state.instantiate_template(doc_params, "HintText", layout, root, title)?;
	let mut bp = TemplateParams::new();
	bp.insert("id", "headset_brightness");
	bp.insert("min", "20");
	bp.insert("max", "150");
	bp.insert("step", "5");
	bp.insert_str("value", brightness.to_string());
	bp.insert_str("text", format!("{brightness}%"));
	parser_state.instantiate_template(doc_params, "HeadsetSlider", layout, root, bp)?;
	parser_state
		.fetch_component_as::<ComponentSlider>("headset_brightness")?
		.on_value_changed(Box::new({
			let tasks = tasks.clone();
			move |_common, e| {
				tasks.push(Task::SetBrightness(e.value.round() as i32));
			}
		}));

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

	let mut title = TemplateParams::new();
	title.insert(
		"text",
		"Автовимкнення контролерів і трекерів, якщо вони нерухомі й без натискань (як у SteamVR). Діє одразу, перезапуск не потрібен. Увімкнути назад: кнопка на пристрої",
	);
	parser_state.instantiate_template(doc_params, "HintText", layout, root, title)?;
	for (key, caption, make) in [
		("controllers", "Вимикати контролери через (0 = ніколи)", Task::SetIdleControllers as fn(i32) -> Task),
		("trackers", "Вимикати трекери через (0 = ніколи)", Task::SetIdleTrackers as fn(i32) -> Task),
	] {
		let mut t = TemplateParams::new();
		t.insert("text", caption);
		parser_state.instantiate_template(doc_params, "HintText", layout, root, t)?;
		let minutes = idle_get(key, 300) / 60;
		let id = format!("idle_{key}");
		let mut sp = TemplateParams::new();
		sp.insert_str("id", id.clone());
		sp.insert("min", "0");
		sp.insert("max", "30");
		sp.insert("step", "1");
		sp.insert_str("value", minutes.to_string());
		sp.insert_str("text", idle_text(minutes));
		parser_state.instantiate_template(doc_params, "HeadsetSlider", layout, root, sp)?;
		parser_state.fetch_component_as::<ComponentSlider>(&id)?.on_value_changed(Box::new({
			let tasks = tasks.clone();
			move |_common, e| {
				tasks.push(make(e.value.round() as i32));
			}
		}));
	}

	choice_button(
		layout, parser_state, doc_params, root, "headset_apply",
		if pending_apply { "Точно? Гра закриється. Натисни ще раз" } else { "Застосувати і перезапустити VR" },
		pending_apply, tasks, Task::Apply,
	)?;
	Ok(())
}
