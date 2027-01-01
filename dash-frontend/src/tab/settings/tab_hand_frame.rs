//! «Рамка руками»: a photo of what is between the hands (overlays/hand_frame.rs in WayVR).
//! Created with Claude (AI).

use wgui::layout::WidgetID;
use wlx_common::hand_frame::{AimEye, PoseCare, SCALE_RANGE};

use crate::tab::settings::{
	SettingType,
	macros::{MacroParams, options_category_text, options_checkbox, options_dropdown, options_slider_f32},
	tab_controllers::hint,
};

pub fn mount(mp: &mut MacroParams, id_parent: WidgetID) -> anyhow::Result<()> {
	let c = options_category_text(mp, id_parent, "Рамка руками", "@/dashboard/watch_frame.svg")?;
	for text in [
		"Стисни обидва контролери й склади з рук рамку, як фотограф: одна рука знизу, друга зверху навскіс.",
		"Правий курок — зняти. Лівий курок — фото, переклад або QR-код. Правий стік — розмір. Відпусти руки — нічого не станеться.",
		"Фото лежать у «Картинки», папка «Рамка руками».",
	] {
		hint(mp.layout, mp.parser_state, mp.doc_params, c, text)?;
	}
	options_checkbox(mp, c, SettingType::HandFrame)?;
	options_dropdown::<AimEye>(mp, c, &SettingType::HandFrameEye)?;
	options_dropdown::<PoseCare>(mp, c, &SettingType::HandFrameCare)?;
	options_slider_f32(mp, c, SettingType::HandFrameScale, SCALE_RANGE.0, SCALE_RANGE.1, 0.05)?;
	options_checkbox(mp, c, SettingType::HandFrameCopy)
}
