//! «Годинник»: size, wrist, side, offset, tilt, opacity, auto-hide and the lock of the watch.
//! The buttons (which, in what order) are in «Кнопки годинника». Created with Claude (AI).

use std::rc::Rc;

use wgui::{
	components::button::ComponentButton,
	layout::WidgetID,
	parser::{Fetchable, TemplateParams},
	task::Tasks,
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
	options_checkbox(mp, c, SettingType::WatchLocked)?;

	text_button(
		mp,
		c,
		"Повернути годинник на зап'ясток",
		"Забути місце, куди його повісила рука: знову звичайне місце плюс повзунки вище",
		|tasks| tasks.push(Task::WatchBackToWrist),
	)?;

	// back to the default look
	text_button(
		mp,
		c,
		"Скинути вигляд годинника",
		"Місце, розмір, бік, зсув і нахил як за замовчуванням (перезайди в налаштування, щоб побачити повзунки)",
		|tasks| {
			tasks.push(Task::WatchBackToWrist);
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
		},
	)
}

fn text_button(
	mp: &mut MacroParams,
	parent: WidgetID,
	text: &str,
	tooltip: &str,
	on_click: impl Fn(&Tasks<Task>) + 'static,
) -> anyhow::Result<()> {
	let id = format!("{}", mp.idx);
	mp.idx += 1;
	let mut p = TemplateParams::new();
	p.insert("id", &id);
	p.insert("text", text);
	p.insert("tooltip", tooltip);
	p.insert("icon", "@/dashboard/back.svg");
	mp.parser_state
		.instantiate_template(mp.doc_params, "ButtonRawText", mp.layout, parent, p)?;
	mp.parser_state.fetch_component_as::<ComponentButton>(&id)?.on_click(Rc::new({
		let tasks = mp.tasks.clone();
		move |_c, _e| {
			on_click(&tasks);
			Ok(())
		}
	}));
	Ok(())
}
