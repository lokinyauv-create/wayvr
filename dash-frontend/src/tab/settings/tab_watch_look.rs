//! «Годинник»: size, wrist, side, offset, tilt, opacity and auto-hide of the watch.
//! The buttons (which, in what order) are in «Кнопки годинника». Created with Claude (AI).

use std::rc::Rc;

use wgui::{
	components::button::ComponentButton,
	layout::WidgetID,
	parser::{Fetchable, TemplateParams},
};

use crate::tab::settings::{
	SettingType, Task,
	macros::{MacroParams, options_category_text, options_checkbox, options_slider_f32},
};

pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<()> {
	let c = options_category_text(mp, id_parent, "Годинник", "@/dashboard/watch.svg")?;
	options_slider_f32(mp, c, SettingType::WatchScale, 0.6, 1.6, 0.05)?;
	options_checkbox(mp, c, SettingType::WatchRight)?;
	options_checkbox(mp, c, SettingType::WatchInner)?;
	options_slider_f32(mp, c, SettingType::WatchOffX, -0.1, 0.1, 0.005)?;
	options_slider_f32(mp, c, SettingType::WatchOffY, -0.1, 0.1, 0.005)?;
	options_slider_f32(mp, c, SettingType::WatchOffZ, -0.1, 0.1, 0.005)?;
	options_slider_f32(mp, c, SettingType::WatchTilt, -90.0, 90.0, 5.0)?;
	options_slider_f32(mp, c, SettingType::WatchOpacity, 0.2, 1.0, 0.05)?;
	options_checkbox(mp, c, SettingType::WatchAutohide)?;

	// back to the default look
	let id = format!("{}", mp.idx);
	mp.idx += 1;
	let mut p = TemplateParams::new();
	p.insert("id", &id);
	p.insert("text", "Скинути вигляд годинника");
	p.insert("tooltip", "Розмір, бік, зсув і нахил як за замовчуванням (перезайди в налаштування, щоб побачити повзунки)");
	p.insert("icon", "@/dashboard/back.svg");
	mp.parser_state
		.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, c, p)?;
	mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
		let tasks = mp.tasks.clone();
		move |_c, _e| {
			for (s, v) in [
				(SettingType::WatchScale, 1.0),
				(SettingType::WatchOffX, 0.0),
				(SettingType::WatchOffY, 0.0),
				(SettingType::WatchOffZ, 0.0),
				(SettingType::WatchTilt, 0.0),
				(SettingType::WatchOpacity, 1.0),
			] {
				tasks.push(Task::UpdateFloat(s, v));
			}
			for (s, v) in [
				(SettingType::WatchRight, false),
				(SettingType::WatchInner, false),
				(SettingType::WatchAutohide, true),
			] {
				tasks.push(Task::UpdateBool(s, v));
			}
			Ok(())
		}
	}));
	Ok(())
}
