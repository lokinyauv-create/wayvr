use std::rc::Rc;

use wgui::{
	components::button::ComponentButton,
	globals::WguiGlobals,
	layout::WidgetID,
	parser::{Fetchable, TemplateParams},
	task::Tasks,
};

use crate::{
	frontend::FrontendTasks,
	tab::settings::{
		SettingType, SettingsMountParams, horiz_cell,
		macros::{options_category, options_checkbox, options_dropdown, options_slider_f32},
		mount_requires_restart,
	},
	util::popup_manager::PopupHolder,
	views::{ViewUpdateParams, color_palettes, theme_editor},
};

#[derive(Clone)]
enum Task {
	OpenColorPalettes,
	OpenThemeEditor,
	/// "Сакура" / "Фіолет" (flat looks), or "" = the standard one (the palette that was used before)
	SetLook(&'static str),
}

const SAKURA: &str = "Сакура";

fn prev_palette_path() -> std::path::PathBuf {
	wlx_common::config_io::get_config_root().join("look_before_sakura.txt")
}

pub struct State {
	popup_color_palettes: PopupHolder<color_palettes::View>,
	popup_theme_editor: PopupHolder<theme_editor::View>,
	frontend_tasks: FrontendTasks,
	globals: WguiGlobals,
	tasks: Tasks<Task>,
}

impl State {
	pub fn update(&mut self, par: &mut ViewUpdateParams) -> anyhow::Result<()> {
		self.popup_color_palettes.update(par)?;
		self.popup_theme_editor.update(par)?;

		for task in self.tasks.drain() {
			match task {
				Task::OpenColorPalettes => {
					color_palettes::mount_popup(
						self.frontend_tasks.clone(),
						self.globals.clone(),
						self.popup_color_palettes.clone(),
						par.general_config.color_palette.clone(),
						{
							let tasks = self.tasks.clone();
							Rc::new(move || tasks.push(Task::OpenThemeEditor))
						},
					);
				}
				Task::SetLook(look) => {
					let cur = par.general_config.color_palette.to_string();
					let cur_flat = wlx_common::palette::is_flat_palette(&cur);
					let new = if !look.is_empty() {
						if !cur_flat {
							let _ = std::fs::write(prev_palette_path(), &cur);
						}
						look.to_string()
					} else if cur_flat {
						std::fs::read_to_string(prev_palette_path())
							.ok()
							.map(|s| s.trim().to_string())
							.filter(|s| !s.is_empty() && !wlx_common::palette::is_flat_palette(s))
							.unwrap_or_else(|| "Lokinya".to_string())
					} else {
						cur
					};
					let mut globals = par.layout.state.globals.get();
					globals.palette = wlx_common::palette::load_palette(&new);
					par.general_config.color_palette = new.into();
					par.layout.tasks.push(wgui::layout::LayoutTask::RefreshPalette);
					self.frontend_tasks.push(crate::frontend::FrontendTask::SetTab(crate::tab::TabType::Settings));
					par.config_change_kind.replace(wlx_common::dash_interface::ConfigChangeKind::WguiColorPaletteChange);
				}
				Task::OpenThemeEditor => {
					theme_editor::mount_popup(
						self.frontend_tasks.clone(),
						self.globals.clone(),
						self.popup_theme_editor.clone(),
						par.general_config.color_palette.clone(),
					);
				}
			}
		}
		Ok(())
	}
}

impl State {
	pub fn mount(par: SettingsMountParams) -> anyhow::Result<State> {
		let tasks = Tasks::<Task>::new();
		let popup = PopupHolder::<color_palettes::View>::default();

		let c = options_category(
			par.mp,
			par.id_parent,
			"APP_SETTINGS.LOOK_AND_FEEL",
			"@/dashboard/palette.svg",
		)?;
		// the look: standard or "Сакура" (flat, pastel); the choice is the palette, so it is saved
		{
			let cur = par.mp.config.color_palette.to_string();
			super::tab_controllers::hint(par.mp.layout, par.mp.parser_state, par.mp.doc_params, c, "Вигляд:")?;
			let r = super::tab_controllers::row(par.mp.layout, c)?;
			for (id, text, look) in [("look_standard", "Стандартний", ""), ("look_sakura", "Сакура", SAKURA), ("look_violet", "Фіолет", "Фіолет")] {
				let selected = if look.is_empty() { !wlx_common::palette::is_flat_palette(&cur) } else { cur == look };
				super::tab_controllers::choice_button(
					par.mp.layout, par.mp.parser_state, par.mp.doc_params, r, id, text,
					selected, &tasks, Task::SetLook(look),
				)?;
			}
		}
		create_color_palettes_button(par.mp, c, tasks.clone(), &popup)?;
		create_theme_editor_button(par.mp, c, tasks.clone())?;
		options_dropdown::<wlx_common::locale::Language>(par.mp, c, &SettingType::Language)?;
		options_checkbox(par.mp, c, SettingType::OpaqueBackground)?;
		options_checkbox(par.mp, c, SettingType::HideGrabHelp)?;
		options_slider_f32(par.mp, c, SettingType::DefaultCurvature, 0.0, 0.5, 0.05)?; // min, max, step
		options_slider_f32(par.mp, c, SettingType::DefaultOpacity, 0.05, 1.0, 0.05)?; // min, max, step
		options_slider_f32(par.mp, c, SettingType::DefaultOverlayScale, 0.7, 1.5, 0.05)?; // min, max, step
		options_slider_f32(par.mp, c, SettingType::UiAnimationSpeed, 0.5, 5.0, 0.1)?; // min, max, step
		options_slider_f32(par.mp, c, SettingType::UiGradientIntensity, 0.0, 1.0, 0.05)?; // min, max, step
		options_slider_f32(par.mp, c, SettingType::UiRoundMultiplier, 0.1, 5.0, 0.1)?;
		options_checkbox(par.mp, c, SettingType::Clock12h)?;
		Ok(State {
			popup_color_palettes: popup,
			popup_theme_editor: PopupHolder::default(),
			frontend_tasks: par.frontend_tasks.clone(),
			globals: par.mp.doc_params.globals.clone(),
			tasks,
		})
	}
}

fn create_color_palettes_button(
	mp: &mut crate::tab::settings::macros::MacroParams,
	parent: WidgetID,
	tasks: Tasks<Task>,
	_popup: &PopupHolder<color_palettes::View>,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;

	let id_cell = horiz_cell(mp.layout, parent)?;

	let mut params = TemplateParams::new();
	params.insert("id", &id);
	params.insert("translation", "APP_SETTINGS.COLOR_PALETTE");
	params.insert("icon", "@/dashboard/palette.svg");

	mp.parser_state
		.instantiate_template(mp.doc_params, "ButtonText", mp.layout, id_cell, params)?;

	let btn = mp.parser_state.fetch_component_as::<ComponentButton>(&id)?;
	btn.on_click(Rc::new({
		let tasks = tasks.clone();
		move |_common, _e| {
			tasks.push(Task::OpenColorPalettes);
			Ok(())
		}
	}));

	mount_requires_restart(mp.layout, id_cell)?;

	Ok(())
}

fn create_theme_editor_button(
	mp: &mut crate::tab::settings::macros::MacroParams,
	parent: WidgetID,
	tasks: Tasks<Task>,
) -> anyhow::Result<()> {
	let id = mp.idx.to_string();
	mp.idx += 1;

	let id_cell = horiz_cell(mp.layout, parent)?;

	let mut params = TemplateParams::new();
	params.insert("id", &id);
	params.insert("text", "Змішати свої кольори");
	params.insert("tooltip", "Свій колір кнопок, фону й тексту");
	params.insert("icon", "@/dashboard/magic_wand.svg");

	mp.parser_state
		.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, id_cell, params)?;

	let btn = mp.parser_state.fetch_component_as::<ComponentButton>(&id)?;
	btn.on_click(Rc::new(move |_common, _e| {
		tasks.push(Task::OpenThemeEditor);
		Ok(())
	}));

	Ok(())
}
