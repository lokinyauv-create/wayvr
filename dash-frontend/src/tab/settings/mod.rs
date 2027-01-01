use std::{marker::PhantomData, str::FromStr};

use glam::Vec2;
use strum::{AsRefStr, EnumProperty, EnumString};
use wgui::{
	assets::AssetPathRef,
	color::WguiColorName,
	i18n::Translation,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState},
	renderer_vk::text::{FontWeight, TextStyle, WguiTextShadow},
	taffy::{self, prelude::length},
	task::Tasks,
	widget::{
		div::WidgetDiv,
		label::{WidgetLabel, WidgetLabelParams},
	},
	windowing::context_menu::{self, Blueprint, ContextMenu, TickResult},
};
use wlx_common::{
	config::GeneralConfig,
	dash_interface::ConfigChangeKind,
	hand_frame::{AimEye, PoseCare},
};

use crate::{
	frontend::{Frontend, FrontendTask, FrontendTasks},
	tab::settings::macros::MacroParams,
	views::ViewUpdateParams,
};

mod macros;
mod tab_look_and_feel;
mod tab_bindings;
mod fold;
mod tab_controllers;
mod tab_playspace;
pub use tab_playspace::pattern_for_exec;
mod tab_headset;
mod tab_watch_buttons;
mod tab_room;
mod tab_watch_look;
mod tab_topbar;
mod tab_hand_frame;

#[derive(Clone)]
pub(crate) enum Task {
	OpenContextMenu(Vec2, Vec<context_menu::Cell>),
	UpdateBool(SettingType, bool),
	UpdateFloat(SettingType, f32),
	/// Forget the place where the watch was hung by hand
	WatchBackToWrist,
}

struct SettingsMountParams<'a, 'b> {
	mp: &'a mut MacroParams<'b>,
	frontend_tasks: &'a FrontendTasks,
	id_parent: WidgetID,
}

/// The dashboard's only page: the "look and feel" settings
pub struct TabSettings<T> {
	pub state: ParserState,

	context_menu: ContextMenu,
	look_and_feel: Option<tab_look_and_feel::State>,
	watch_buttons: Option<tab_watch_buttons::State>,
	headset: Option<tab_headset::State>,
	controllers: Option<tab_controllers::State>,
	playspace: Option<tab_playspace::State>,
	bindings: Option<tab_bindings::State>,
	room: Option<tab_room::State>,
	topbar: Option<tab_topbar::State>,

	tasks: Tasks<Task>,
	marker: PhantomData<T>,
}

impl<T> crate::tab::Tab<T> for TabSettings<T> {
	fn get_type(&self) -> crate::tab::TabType {
		crate::tab::TabType::Settings
	}

	fn update(&mut self, frontend: &mut Frontend<T>, _time_ms: u32, data: &mut T) -> anyhow::Result<()> {
		self.update_inner(frontend, data)
	}
}

impl<T> TabSettings<T> {
	pub fn new(frontend: &mut Frontend<T>, parent_id: WidgetID, data: &mut T) -> anyhow::Result<Self> {
		let globals = frontend.layout.state.globals.clone();
		let doc_params = doc_params(&globals);

		let mut state = wgui::parser::parse_from_assets(&doc_params, &mut frontend.layout, parent_id)?;
		let tasks = Tasks::default();

		let root = state.get_widget_id("settings_root")?;
		let feats = frontend.interface.get_feats(data);
		let mut mp = MacroParams {
			layout: &mut frontend.layout,
			parser_state: &mut state,
			doc_params: &doc_params,
			config: frontend.interface.general_config(data),
			tasks: tasks.clone(),
			idx: 9001,
			feats,
		};
		let look_and_feel = tab_look_and_feel::State::mount(SettingsMountParams {
			mp: &mut mp,
			id_parent: root,
			frontend_tasks: &frontend.tasks,
		})?;
		let headset = tab_headset::State::mount(&mut mp, root)?;
		let bindings = tab_bindings::State::mount(&mut mp, root)?;
		let playspace = tab_playspace::State::mount(&mut mp, root, frontend.tasks.clone())?;
		let controllers = tab_controllers::State::mount(&mut mp, root)?;
		let watch_buttons = tab_watch_buttons::State::mount(&mut mp, root)?;
		tab_watch_look::mount(&mut mp, root)?;
		let topbar = tab_topbar::State::mount(&mut mp, root)?;
		let room = tab_room::State::mount(&mut mp, root)?;
		// (a new category goes last: which ones are open is remembered by their position)
		tab_hand_frame::mount(&mut mp, root)?;
		fold::make_folders(mp.layout, mp.parser_state, mp.doc_params, root, true)?;

		Ok(Self {
			tasks,
			state,
			marker: PhantomData,
			context_menu: ContextMenu::default(),
			look_and_feel: Some(look_and_feel),
			watch_buttons: Some(watch_buttons),
			headset: Some(headset),
			controllers: Some(controllers),
			playspace: Some(playspace),
			bindings: Some(bindings),
			room: Some(room),
			topbar: Some(topbar),
		})
	}

	fn update_inner(&mut self, frontend: &mut Frontend<T>, data: &mut T) -> anyhow::Result<()> {
		if let Some(tab) = &mut self.look_and_feel {
			let mut config_change_kind = None;

			tab.update(&mut ViewUpdateParams {
				layout: &mut frontend.layout,
				executor: &frontend.executor,
				general_config: frontend.interface.general_config(data),
				config_change_kind: &mut config_change_kind,
			})?;

			if let Some(kind) = config_change_kind {
				frontend.interface.config_changed(data, kind);
			}
		}

		if let Some(tab) = &mut self.bindings {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
			if tab.take_start_request() {
				frontend.interface.input_learn_start(data);
			}
			if tab.take_cancel_request() {
				frontend.interface.input_learn_cancel(data);
			}
			if tab.is_learning()
				&& let Some(pressed) = frontend.interface.input_learn_poll(data)
			{
				tab.on_learned(&pressed);
				// shown again on the next update
				tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
			}
		}

		if let Some(tab) = &mut self.headset {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
		}

		if let Some(tab) = &mut self.playspace {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
		}

		if let Some(tab) = &mut self.controllers {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
		}

		if let Some(tab) = &mut self.watch_buttons {
			let mut config_change_kind = None;
			let globals = frontend.layout.state.globals.clone();

			tab.update(
				&mut ViewUpdateParams {
					layout: &mut frontend.layout,
					executor: &frontend.executor,
					general_config: frontend.interface.general_config(data),
					config_change_kind: &mut config_change_kind,
				},
				&mut self.state,
				&doc_params(&globals),
			)?;

			if let Some(kind) = config_change_kind {
				frontend.interface.config_changed(data, kind);
			}
		}

		if let Some(tab) = &mut self.topbar {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals), frontend.interface.general_config(data))?;
		}

		if let Some(tab) = &mut self.room {
			let globals = frontend.layout.state.globals.clone();
			tab.update(&mut frontend.layout, &mut self.state, &doc_params(&globals))?;
		}

		let mut changed = None;
		for task in self.tasks.drain() {
			match task {
				Task::UpdateBool(setting, n) => {
					if let Some(task) = setting.get_frontend_task() {
						frontend.tasks.push(task)
					}
					let config = frontend.interface.general_config(data);
					*setting.mut_bool(config) = n;
					changed = Some(ConfigChangeKind::OverlayConfig);
				}
				Task::UpdateFloat(setting, n) => {
					if let Some(task) = setting.get_frontend_task() {
						frontend.tasks.push(task)
					}
					let config = frontend.interface.general_config(data);
					*setting.mut_f32(config) = n;
					changed = Some(ConfigChangeKind::OverlayConfig);
				}
				Task::WatchBackToWrist => {
					frontend.interface.general_config(data).watch_place = None;
					changed = Some(ConfigChangeKind::OverlayConfig);
				}
				Task::OpenContextMenu(position, cells) => {
					self.context_menu.open(context_menu::OpenParams {
						on_custom_attribs: None,
						position,
						blueprint: Blueprint::Cells(cells),
					});
				}
			}
		}

		// Dropdown handling
		if let TickResult::Action(name) = self.context_menu.tick(&mut frontend.layout, &mut self.state)?
			&& let (Some(setting), Some(id), Some(value), Some(text), Some(translated)) = {
				let mut s = name.splitn(5, ';');
				(s.next(), s.next(), s.next(), s.next(), s.next())
			} {
			let mut common = frontend.layout.common();
			let mut label = self
				.state
				.fetch_widget_as::<WidgetLabel>(common.state, &format!("{id}_value"))?;

			let translation = Translation {
				text: text.into(),
				translated: translated == "1",
			};

			label.set_text(&mut common, translation);

			let setting = SettingType::from_str(setting).expect("Invalid Enum string");
			let config = frontend.interface.general_config(data);
			setting.set_enum(config, value);
			changed = Some(ConfigChangeKind::OverlayConfig);
		}

		// Notify overlays of the change
		if let Some(changed) = changed {
			frontend.interface.config_changed(data, changed);
		}

		Ok(())
	}
}

// Sorted alphabetically
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, Eq, PartialEq, AsRefStr, EnumString)]
pub(crate) enum SettingType {
	Clock12h,
	DefaultCurvature,
	DefaultOpacity,
	DefaultOverlayScale,
	GrabForce,
	EcoMode,
	GrabAntiSlip,
	GrabSensitivity,
	HandFrame,
	HandFrameCare,
	HandFrameCopy,
	HandFrameEye,
	HandFrameScale,
	HapticsEnabled,
	HapticsStrength,
	HideGrabHelp,
	Language,
	OpaqueBackground,
	OverlaySmoothing,
	VoiceSilence,
	AutoCapital,
	BlockOnClickOnly,
	WatchScale,
	WatchRight,
	WatchInner,
	WatchOffX,
	WatchOffY,
	WatchOffZ,
	WatchTilt,
	WatchOpacity,
	WatchAutohide,
	WatchLocked,
	ScrollLeftStick,
	UiAnimationSpeed,
	UiGradientIntensity,
	UiRoundMultiplier,
}

impl SettingType {
	pub fn mut_bool(self, config: &mut GeneralConfig) -> &mut bool {
		match self {
			Self::Clock12h => &mut config.clock_12h,
			Self::EcoMode => &mut config.eco_mode,
			Self::GrabAntiSlip => &mut config.grab_anti_slip,
			Self::AutoCapital => &mut config.auto_capital,
			Self::BlockOnClickOnly => &mut config.block_game_input_on_click_only,
			Self::WatchRight => &mut config.watch_right_hand,
			Self::WatchInner => &mut config.watch_inner_side,
			Self::WatchAutohide => &mut config.watch_autohide,
			Self::WatchLocked => &mut config.watch_locked,
			Self::ScrollLeftStick => &mut config.scroll_with_left_stick,
			Self::HandFrame => &mut config.hand_frame,
			Self::HandFrameCopy => &mut config.hand_frame_copy,
			Self::HapticsEnabled => &mut config.haptics_enabled,
			Self::HideGrabHelp => &mut config.hide_grab_help,
			Self::OpaqueBackground => &mut config.opaque_background,
			_ => panic!("Requested bool for non-bool SettingType"),
		}
	}

	pub fn mut_f32(self, config: &mut GeneralConfig) -> &mut f32 {
		match self {
			Self::DefaultCurvature => &mut config.default_curvature,
			Self::DefaultOpacity => &mut config.default_opacity,
			Self::DefaultOverlayScale => &mut config.default_overlay_scale,
			Self::GrabForce => &mut config.grab_force,
			Self::GrabSensitivity => &mut config.grab_sensitivity,
			Self::HandFrameScale => &mut config.hand_frame_scale,
			Self::HapticsStrength => &mut config.haptics_strength,
			Self::OverlaySmoothing => &mut config.overlay_smoothing,
			Self::WatchScale => &mut config.watch_scale,
			Self::WatchOffX => &mut config.watch_offset_x,
			Self::WatchOffY => &mut config.watch_offset_y,
			Self::WatchOffZ => &mut config.watch_offset_z,
			Self::WatchTilt => &mut config.watch_tilt_deg,
			Self::WatchOpacity => &mut config.watch_opacity,
			Self::VoiceSilence => &mut config.voice_silence_s,
			Self::UiAnimationSpeed => &mut config.ui_animation_speed,
			Self::UiGradientIntensity => &mut config.ui_gradient_intensity,
			Self::UiRoundMultiplier => &mut config.ui_round_multiplier,
			_ => panic!("Requested f32 for non-f32 SettingType"),
		}
	}

	pub fn set_enum(self, config: &mut GeneralConfig, value: &str) {
		match self {
			Self::Language => {
				config.language = Some(wlx_common::locale::Language::from_str(value).expect("Invalid enum value!"))
			}
			Self::HandFrameEye => config.hand_frame_eye = AimEye::from_str(value).expect("Invalid enum value!"),
			Self::HandFrameCare => config.hand_frame_care = PoseCare::from_str(value).expect("Invalid enum value!"),
			_ => panic!("Requested enum for non-enum SettingType"),
		}
	}

	fn get_enum_title(self, config: &mut GeneralConfig) -> Translation {
		match self {
			Self::Language => match &config.language {
				Some(lang) => Self::get_enum_title_inner(*lang),
				None => Translation::from_translation_key("APP_SETTINGS.OPTION.AUTO"),
			},
			Self::HandFrameEye => Self::get_enum_title_inner(config.hand_frame_eye),
			Self::HandFrameCare => Self::get_enum_title_inner(config.hand_frame_care),
			_ => panic!("Requested enum for non-enum SettingType"),
		}
	}

	fn get_enum_title_inner<E>(value: E) -> Translation
	where
		E: EnumProperty + AsRef<str>,
	{
		value
			.get_str("Translation")
			.map(Translation::from_translation_key)
			.or_else(|| value.get_str("Text").map(Translation::from_raw_text))
			.unwrap_or_else(|| Translation::from_raw_text(value.as_ref()))
	}

	fn get_enum_tooltip_inner<E>(value: E) -> Option<Translation>
	where
		E: EnumProperty + AsRef<str>,
	{
		value.get_str("Tooltip").map(Translation::from_translation_key)
	}

	/// Ok is translation, Err is raw text
	/// `match` sorted alphabetically
	fn get_translation(self) -> Result<&'static str, &'static str> {
		match self {
			Self::Clock12h => Ok("APP_SETTINGS.CLOCK_12H"),
			Self::DefaultCurvature => Ok("APP_SETTINGS.DEFAULT_CURVATURE"),
			Self::DefaultOpacity => Ok("APP_SETTINGS.DEFAULT_OPACITY"),
			Self::DefaultOverlayScale => Ok("APP_SETTINGS.DEFAULT_OVERLAY_SCALE"),
			Self::GrabForce => Err("Сила стиску для захоплення (дотик без тиску не бере): м'яко 0.03 … сильно 0.4"),
			Self::GrabSensitivity => Err("Чутливість захоплення: легко 0.15 … міцно 0.95 (як у VRChat 0.70)"),
			Self::HandFrame => Err("Рамка руками ввімкнена (вимкнено — працює лише після кнопки «Рамка» на годиннику)"),
			Self::HandFrameCare => Err("Наскільки точно складати руки"),
			Self::HandFrameCopy => Err("Кожне фото одразу копіювати, щоб вставити (Ctrl+V)"),
			Self::HandFrameEye => Err("Яким оком ти дивишся крізь рамку"),
			Self::HandFrameScale => Err("Розмір рамки (1.0 — кути точно в руках)"),
			Self::EcoMode => Err("Режим економії: рідше оновлювати вікна, поки ти ні на що не наводиш промінь"),
			Self::WatchScale => Err("Розмір годинника (1.0 = звичайний, 0.6–1.6)"),
			Self::WatchRight => Err("Годинник на правому зап'ясті (вимкнено — на лівому)"),
			Self::WatchInner => Err("Годинник із внутрішнього боку зап'ястя"),
			Self::WatchOffX => Err("Зсув годинника убік, м"),
			Self::WatchOffY => Err("Зсув годинника від зап'ястя вгору/вниз, м"),
			Self::WatchOffZ => Err("Зсув годинника вздовж руки, м"),
			Self::WatchTilt => Err("Нахил годинника, градуси"),
			Self::WatchOpacity => Err("Яскравість годинника (0.2–1.0)"),
			Self::WatchAutohide => Err("Годинник зникає, коли не дивишся на зап'ясток"),
			Self::WatchLocked => Err("Годинник закріплено: рука його не зрушить (така сама кнопка є на годиннику)"),
			Self::BlockOnClickOnly => Err("Гра не блокується, поки промінь лише наведений на вікно (ходьба лівим стіком працює); блок — від натискання"),
			Self::ScrollLeftStick => Err("Лівий стік гортає вікна (вимкнено — лівий стік лишається грі для ходьби)"),
			Self::AutoCapital => Err("Клавіатура: велика літера після . ! ? і пробілу"),
			Self::GrabAntiSlip => Err("Не випускати вікно з руки при швидкому русі (захист від вислизання)"),
			Self::VoiceSilence => Err("Голос: скільки секунд тиші закінчують запис (1–6)"),
			Self::OverlaySmoothing => Err("Згладжування вікон, що ходять за рукою чи шоломом: 0 вимкнено … 0.9 дуже м'яко"),
			Self::HapticsEnabled => Err("Вібрація контролера (наведення, клавіші, захоплення, клік)"),
			Self::HapticsStrength => Err("Сила вібрації: ледь 0.1 … на повну 1.0"),
			Self::HideGrabHelp => Ok("APP_SETTINGS.HIDE_GRAB_HELP"),
			Self::Language => Ok("APP_SETTINGS.LANGUAGE"),
			Self::OpaqueBackground => Ok("APP_SETTINGS.OPAQUE_BACKGROUND"),
			Self::UiAnimationSpeed => Ok("APP_SETTINGS.ANIMATION_SPEED"),
			Self::UiGradientIntensity => Ok("APP_SETTINGS.UI_GRADIENT_INTENSITY"),
			Self::UiRoundMultiplier => Ok("APP_SETTINGS.ROUND_MULTIPLIER"),
		}
	}

	/// `match` sorted alphabetically
	fn get_tooltip(self) -> Option<&'static str> {
		match self {
			Self::DefaultCurvature => Some("APP_SETTINGS.OVERLAY_DEFAULTS_HELP"),
			Self::DefaultOpacity => Some("APP_SETTINGS.OVERLAY_DEFAULTS_HELP"),
			Self::DefaultOverlayScale => Some("APP_SETTINGS.DEFAULT_OVERLAY_SCALE_HELP"),
			_ => None,
		}
	}

	fn requires_restart(self) -> bool {
		matches!(
			self,
			Self::UiAnimationSpeed | Self::UiRoundMultiplier | Self::UiGradientIntensity | Self::Language
		)
	}

	fn get_frontend_task(self) -> Option<FrontendTask> {
		match self {
			Self::Clock12h => Some(FrontendTask::RefreshClock),
			Self::OpaqueBackground => Some(FrontendTask::RefreshBackground),
			_ => None,
		}
	}
}

// creates a simple div with horizontal, centered flow
pub fn horiz_cell(layout: &mut Layout, parent: WidgetID) -> anyhow::Result<WidgetID> {
	let (pair, _) = layout.add_child(
		parent,
		WidgetDiv::create(),
		taffy::Style {
			flex_direction: taffy::FlexDirection::Row,
			align_items: Some(taffy::AlignItems::CENTER),
			gap: length(8.0_f32),
			..Default::default()
		},
	)?;

	Ok(pair.id)
}

fn mount_requires_restart(layout: &mut Layout, parent: WidgetID) -> anyhow::Result<()> {
	let content = Translation::from_translation_key("APP_SETTINGS.REQUIRES_RESTART");
	let label = WidgetLabel::create(
		&mut layout.state,
		WidgetLabelParams {
			content,
			style: TextStyle {
				wrap: false,
				color: Some(WguiColorName::Danger.into()),
				weight: Some(FontWeight::Bold),
				size: Some(10.0),
				shadow: Some(WguiTextShadow {
					x: 2.0,
					y: 2.0,
					..Default::default()
				}),
				..Default::default()
			},
			..Default::default()
		},
	);

	layout.add_child(parent, label, Default::default())?;
	Ok(())
}

fn doc_params(globals: &'_ wgui::globals::WguiGlobals) -> ParseDocumentParams<'_> {
	ParseDocumentParams {
		globals: globals.clone(),
		path: AssetPathRef::BuiltIn("gui/tab/settings.xml"),
		extra: Default::default(),
	}
}
